# ai-rs Dockerfile — musl 静的ビルド + distroless (設計書 §12)
#
# MCP stdio を同コンテナで使う場合は debian:bookworm-slim + tini 構成への
# 切り替えが必要 (設計書 §12.1 の決定 matrix 参照)。

# ---------- builder ----------
FROM rust:bookworm AS builder

# rusqlite(bundled) の C ビルドと musl 静的リンクのために musl-gcc を使う
RUN apt-get update && apt-get install -y musl-tools --no-install-recommends \
  && rm -rf /var/lib/apt/lists/*
RUN rustup target add x86_64-unknown-linux-musl

WORKDIR /build
COPY . .

RUN cargo build --release --locked --target x86_64-unknown-linux-musl \
  && cp target/x86_64-unknown-linux-musl/release/ai /ai-binary

# ---------- runtime ----------
# distroless には /usr/share/fonts も fontconfig も無いため、
# フォントは必ず assets 同梱か外部マウントで明示配置する (設計書 §8.1)
FROM gcr.io/distroless/cc-debian12

COPY --from=builder /ai-binary /ai

# データディレクトリ (sqlite, PLAYBOOK.md, prompts/, font.ttf 等) は
# /data をボリュームマウントする想定
WORKDIR /data

USER nonroot

ENTRYPOINT ["/ai"]
