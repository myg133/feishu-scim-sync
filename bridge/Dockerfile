# 飞书事件长连接桥（官方 Python SDK 承担私有 WS 协议）
FROM python:3.12-slim

# 内网/国内构建加速
ARG PIP_INDEX_URL=https://pypi.tuna.tsinghua.edu.cn/simple
ENV PYTHONUNBUFFERED=1 \
    PIP_NO_CACHE_DIR=1 \
    PIP_DISABLE_PIP_VERSION_CHECK=1

RUN pip install -i "$PIP_INDEX_URL" "lark-oapi==1.9.0"

RUN useradd --system --uid 10001 --create-home bridge

WORKDIR /app
COPY bridge.py /app/bridge.py
RUN chown -R bridge /app

USER bridge
ENTRYPOINT ["python", "-u", "/app/bridge.py"]
