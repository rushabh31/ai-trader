# One image, many services: each compose service runs a different `harness` subcommand, so the
# API, chart gateway, research workers and the order service deploy and scale independently.
FROM python:3.13-slim AS base
ENV PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1 PIP_NO_CACHE_DIR=1
RUN groupadd -g 10001 harness && useradd -u 10001 -g harness -m -s /usr/sbin/nologin harness
WORKDIR /app
COPY pyproject.toml README.md ./
COPY src ./src
RUN pip install --upgrade pip && pip install .
COPY config/harness.example.yaml /app/config/harness.yaml
COPY config/harness.alpaca.yaml /app/config/harness.alpaca.yaml
RUN chmod -R a+rX /app/config
USER harness
ENV HARNESS_CONFIG=/app/config/harness.yaml
ENTRYPOINT ["harness"]
CMD ["--help"]
