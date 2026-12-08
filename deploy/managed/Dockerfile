FROM docker:29-cli@sha256:4e60c31615e83523afbb59773b25d055c0da9edcd5f80a4c6a6eebad49de1a25 AS engine
FROM docker/compose-bin:v2.40.3@sha256:e39da8206cc48c6e2c99ce371935eef9d7eff7db600a993fd357de8b75621edf AS compose
FROM ghcr.io/miqonee/kaponir-proxy@sha256:5b5ba7d7e7fbae5427a6397e8ef481e9e57367674965a58f06803d9eeb7b0369 AS verifier
FROM python:3.13-slim-trixie@sha256:168d3a5d10f2152f8e8d77b6843ac82c22a846cfefeef7afdf9aa630404e82a7
RUN --mount=from=engine,source=/usr/local/bin/docker,target=/tmp/docker \
    --mount=from=compose,source=/docker-compose,target=/tmp/docker-compose \
    --mount=from=verifier,source=/usr/local/bin/kaponir,target=/tmp/kaponir \
    --mount=type=bind,target=/src \
    install -D /tmp/docker /usr/bin/docker && \
    install -D /tmp/docker-compose /usr/local/libexec/docker/cli-plugins/docker-compose && \
    install -D /tmp/kaponir /usr/local/bin/kaponir && \
    install -Dm644 /src/compose.community.yaml /opt/kaponir/application.yaml && \
    install -m644 /src/scripts/community-compose-update.py /opt/kaponir/community_compose.py && \
    install -m644 /src/scripts/community-update-agent.py /opt/kaponir/host_agent.py && \
    install -m644 /src/deploy/managed/agent.py /opt/kaponir/agent.py
WORKDIR /opt/kaponir
ENV PYTHONUNBUFFERED=1 PYTHONDONTWRITEBYTECODE=1 KAPONIR_HOME=/state/verifier
ENTRYPOINT ["python3", "-E", "-s", "-u", "agent.py"]
