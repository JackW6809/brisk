# The on-demand data proxy (scripts/osm_ondemand.py) as a container beside
# the openstreetmap-website compose project. See compose.yaml here.
FROM python:3.13-slim

RUN apt-get update \
 && apt-get install -y --no-install-recommends osmium-tool curl ca-certificates tzdata \
 && rm -rf /var/lib/apt/lists/*

# The proxy runs its SQL with `docker exec` into the database container,
# through the host's Docker socket.
COPY --from=docker:cli /usr/local/bin/docker /usr/local/bin/docker

COPY osm_ondemand.py /app/osm_ondemand.py

ENV OSM_ONDEMAND_DIR=/data \
    OSM_ONDEMAND_BIND=0.0.0.0 \
    OSM_UPSTREAM_HOST=web \
    OSM_UPSTREAM_PORT=3000 \
    PYTHONUNBUFFERED=1

EXPOSE 3001
ENTRYPOINT ["python3", "/app/osm_ondemand.py"]
CMD ["serve", "--port", "3001"]
