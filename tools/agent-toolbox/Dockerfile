FROM python:3.12-slim

ENV PYTHONUNBUFFERED=1 \
    PYTHONDONTWRITEBYTECODE=1 \
    TOOLBOX_WORKSPACE=/workspace \
    TOOLBOX_BIND=0.0.0.0

WORKDIR /app

COPY server.py /app/server.py

RUN mkdir -p /workspace && chown 65532:65532 /workspace

USER 65532:65532

EXPOSE 8791

CMD ["python3", "server.py"]
