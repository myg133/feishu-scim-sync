#!/usr/bin/env python3
"""飞书事件长连接桥：收通讯录事件 → 触发本地同步。

为什么不自己实现协议：飞书的 WebSocket 是私有 protobuf 帧（pbbp2），官方只提供
Go / Python / Java / Node SDK，没有 Rust 版。与其在 Rust 里复刻一套会随飞书升级
而失效的协议，不如用官方 SDK 承担协议细节，本进程只做「事件 → HTTP 触发」。

拓扑（同一个 Pod 内）：

    ws-bridge (本进程)  ──POST /trigger──▶  sync (Rust)  ──▶  SkillGarden SCIM

桥不需要公网入口：长连接是出站 TCP，飞书侧主动推送。
"""

import os
import sys
import threading
import time
import urllib.request

import lark_oapi as lark
from lark_oapi.event.dispatcher_handler import EventDispatcherHandler
from lark_oapi.ws import Client

APP_ID = os.environ["FEISHU_APP_ID"]
APP_SECRET = os.environ["FEISHU_APP_SECRET"]
TRIGGER_URL = os.getenv("TRIGGER_URL", "http://127.0.0.1:8080/trigger")
HEARTBEAT = os.getenv("HEARTBEAT_FILE", "/tmp/bridge-heartbeat")

# 需要订阅的事件：人员增删改、部门增删改、通讯录授权范围变化
# （范围变化会导致我们可见的人变多/变少，必须重跑一轮）
EVENTS = [
    "contact_user_created_v3",
    "contact_user_updated_v3",
    "contact_user_deleted_v3",
    "contact_department_created_v3",
    "contact_department_updated_v3",
    "contact_department_deleted_v3",
    "contact_scope_updated_v3",
]


def heartbeat_loop() -> None:
    """供 k8s 探针判断桥是否还活着（长连接卡死时进程可能仍在）。"""
    while True:
        try:
            with open(HEARTBEAT, "w", encoding="utf-8") as fh:
                fh.write(str(int(time.time())))
        except OSError as exc:  # 心跳写不了不该让进程崩
            print(f"[bridge] heartbeat failed: {exc}", flush=True)
        time.sleep(20)


def trigger_sync(event_name: str) -> None:
    try:
        req = urllib.request.Request(
            TRIGGER_URL,
            data=b"{}",
            method="POST",
            headers={"Content-Type": "application/json"},
        )
        with urllib.request.urlopen(req, timeout=5) as resp:
            resp.read()
        print(f"[bridge] {event_name} -> sync triggered", flush=True)
    except Exception as exc:  # noqa: BLE001 - 触发失败只记录，不影响长连接
        print(f"[bridge] {event_name} -> trigger failed: {exc}", flush=True)


def make_handler(name: str):
    def handler(_data) -> None:
        trigger_sync(name)

    return handler


def main() -> int:
    builder = EventDispatcherHandler.builder("", "")
    registered = 0
    for event in EVENTS:
        # SDK 只提供 register_p2_<event> 具名方法，没有通用 register(key, handler)。
        # 用 getattr 注册并对缺失项降级，避免 SDK 升级后整个桥起不来。
        method = getattr(builder, f"register_p2_{event}", None)
        if method is None:
            print(f"[bridge] WARN: SDK 缺少事件 {event}，已跳过", flush=True)
            continue
        builder = method(make_handler(event))
        registered += 1

    dispatcher = builder.build()
    print(
        f"[bridge] starting long connection (app={APP_ID}, "
        f"events={registered}/{len(EVENTS)}, trigger={TRIGGER_URL})",
        flush=True,
    )
    threading.Thread(target=heartbeat_loop, daemon=True).start()

    client = Client(
        APP_ID,
        APP_SECRET,
        log_level=lark.LogLevel.INFO,
        event_handler=dispatcher,
        auto_reconnect=True,
    )
    client.start()
    return 0


if __name__ == "__main__":
    sys.exit(main())
