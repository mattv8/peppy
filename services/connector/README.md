# Connector worker

The connector worker links a self-hosted Peppy server to external messaging networks. It is
experimental. It runs as a separate service on the server's internal Docker network, is off by
default, and publishes no port. The hosted service does not support connectors in this release.

The worker is two processes built from one image:

- `peppy-connector` (Rust runtime, `services/connector`) holds the enrolled vault device, syncs
  records and seals network records. It holds the bridge store key and is the only process that
  talks to the server.
- `peppy-connector-bridge` (Go host, `services/connector/bridge`) runs the network modules. It is
  the only process with network egress and keeps an encrypted store keyed by the runtime.

The two talk over a Unix socket with peer-UID checks and a per-connection boot token.

## Enable and disable

Enable the connector in the desktop app: **Settings → Connected apps**. Before enrollment starts,
Peppy shows a custody prompt, titled "Connect apps to this vault?". It names the vault and says
that the connector will be able to decrypt the vault's messages. Cancel the prompt and nothing
changes. Only the vault owner can enable it.

Disable it in the same place. **Connected apps** revokes the connector device and removes its
network registration. **Devices** refuses to revoke the connector device and shows
`connector_managed`, which points back to Connected apps. If the worker cannot be reached when you
disable it, Peppy uses the registration it stored on the desktop, so the disable still goes ahead.

Before a vault's connector runs, every non-revoked device in the vault must publish its
`network_records_capability` record. The record is published on unlock by current builds. Until
every device has published it, the worker keeps the connector idle: it syncs but does not apply
network messages or send. Devices on older builds, including phone apps, must be updated first.

## Enable the overlay

Pass the root `docker-compose.yml` first, then the overlay:

```sh
docker compose -f docker-compose.yml -f infra/compose/compose.connector.yml up -d
```

`PEPPY_CONNECTOR_IMAGE` must be set; Compose fails without it. Pin it by digest
(`registry/name@sha256:…`). Compose does not check that the value is a digest, so review the value
yourself. Do not use a `latest` or other mutable tag.

The worker is published as the signed community image
`hub.docker.visnovsky.us/library/peppy-connector`, with an immutable `sha-<commit>` tag,
`edge`, and stable version tags. The WhatsApp image and desktop plugin come from the
`whatsapp-v*` releases of [mattv8/peppy-plugins](https://github.com/mattv8/peppy-plugins/releases).
Pin the WhatsApp image by digest using the release notes.

To build the image locally, add the build overlay. It tags the image `peppy-connector:local`:

```sh
docker compose -f docker-compose.yml -f infra/compose/compose.connector.yml \
  -f infra/compose/compose.connector-build.yml build
```

Build and test the image on its own with `just connector-image` and `just connector-image-test`,
or `bash infra/docker/test-connector-image.sh peppy-connector:local`.

Without the overlay, the server does not advertise connectors. The server enables them only when
`PEPPY_CONNECTOR_WORKER_URL` is set, which the overlay sets to `http://connector:8092/`.

## Services

| Service | UID:GID | Networks | Role |
| --- | --- | --- | --- |
| `connector-state-init` | root (CHOWN, FOWNER only) | none | Creates directories and the control token, then exits. |
| `connector` | `10001:10100` | `connector-api` (internal) | Rust runtime and internal HTTP API on port 8092. |
| `connector-bridge` | `10002:10100` | `connector-egress` | Go bridge. The only egress. |
| `api` (server) | image user | `private`, `edge`, `connector-api` | Calls the worker with the control token. |

The `connector` and `connector-bridge` services run with a read-only root filesystem, `cap_drop:
[ALL]`, `no-new-privileges`, and a `/tmp` tmpfs. `connector-state-init` also runs read-only and
drops all capabilities, except `CHOWN` and `FOWNER`, and it has no network.

Container limits in the overlay:

| Service | Memory | PIDs |
| --- | --- | --- |
| `connector-state-init` | 64 MiB | 32 |
| `connector` | 512 MiB | 256 |
| `connector-bridge` | 512 MiB | 256 |

## Volumes and permissions

| Volume | Mounted at | Owner, mode | Used by |
| --- | --- | --- | --- |
| `connector-state` | `/var/lib/peppy-connector` | 10001, 0700 | Worker state: lock, storage key, vault databases. |
| `connector-control` | `/run/peppy-connector-control` | root, 0755 | Holds `control-token` (10001, 0400). Read-only for the server and the worker. |
| `connector-socket` | `/run/peppy-connector/bridge` | 10002:10100, 0750 | Holds `bridge.sock` (0660). |
| `connector-token` | `/run/peppy-connector/runtime` | 10001:10100, 0750 | The worker writes `boot-token` (0440) per connection, then removes it. The bridge reads it. |
| `connector-bridge-state` | `/var/lib/peppy-connector-bridge` | 10002, 0700 | Bridge encrypted store. Only the bridge has access. |

The shared group `10100` lets the two containers use the socket and the token directory. Each
process has a different UID. The bridge rejects peers whose UID is not `PEPPY_CONNECTOR_PEER_UID`,
and the worker rejects a bridge whose UID is not `PEPPY_CONNECTOR_BRIDGE_UID`.

`control-token` is generated once by `connector-state-init` and kept on restart. To rotate it,
stop the stack, remove the file from `connector-control`, and start again. Restart the server too.

## Environment

Worker (`connector`):

| Variable | Value in the overlay | Meaning |
| --- | --- | --- |
| `PUBLIC_API_URL` | `${PUBLIC_API_URL:-https://${PUBLIC_HOST:-}}` | Canonical public origin for enrollment. |
| `PEPPY_CONNECTOR_API_URL` | `http://api:8080` | Private server origin. |
| `PEPPY_CONNECTOR_STATE_DIR` | `/var/lib/peppy-connector` | State directory. |
| `PEPPY_CONNECTOR_BIND_ADDR` | `0.0.0.0:8092` | Internal API listener. |
| `PEPPY_CONNECTOR_WORKER_TOKEN_FILE` | `/run/peppy-connector-control/control-token` | Control token for the server. |
| `PEPPY_CONNECTOR_SOCKET_DIR` | `/run/peppy-connector/bridge` | Directory of `bridge.sock`. |
| `PEPPY_CONNECTOR_TOKEN_DIR` | `/run/peppy-connector/runtime` | Directory of `boot-token`. |
| `PEPPY_CONNECTOR_BRIDGE_UID` | `10002` | UID the bridge must run as. |

Bridge (`connector-bridge`):

| Variable | Value in the overlay | Meaning |
| --- | --- | --- |
| `PEPPY_CONNECTOR_SOCKET_DIR` | `/run/peppy-connector/bridge` | Directory where it creates `bridge.sock`. |
| `PEPPY_CONNECTOR_TOKEN_DIR` | `/run/peppy-connector/runtime` | Directory it reads `boot-token` from. |
| `PEPPY_CONNECTOR_PEER_UID` | `10001` | UID the worker must run as. |
| `PEPPY_CONNECTOR_STATE_DIR` | `/var/lib/peppy-connector-bridge` | Encrypted store directory. |

Server (`api`):

| Variable | Value in the overlay | Meaning |
| --- | --- | --- |
| `PEPPY_CONNECTOR_WORKER_URL` | `http://connector:8092/` | Worker API origin. |
| `PEPPY_CONNECTOR_WORKER_TOKEN_FILE` | `/run/peppy-connector-control/control-token` | Control token for the server. |
| `PEPPY_CONNECTOR_WORKER_INTERNAL_HOST` | `connector` | The one non-loopback host allowed over plaintext HTTP. |

The server accepts plaintext HTTP to the worker only for a loopback host or the exact host named in
`PEPPY_CONNECTOR_WORKER_INTERNAL_HOST`. A bare hostname alone is refused. The overlay sets that
variable to `connector`, which resolves only on the internal-only `connector-api` network.

A custom deployment that moves the worker must either use HTTPS for `PEPPY_CONNECTOR_WORKER_URL`,
or set `PEPPY_CONNECTOR_WORKER_INTERNAL_HOST` to the worker's private service name on an internal
network. Traffic between the server and the worker is plaintext only inside that internal network.
It is protected by the constant-time control token, as with the MCP worker.

## One vault per worker

A worker serves one vault. The bridge protocol has no vault field, so a worker binds to the first
vault that completes enrollment. Later vaults receive `409 connector_in_use`. To connect another
vault, run another worker stack with its own volumes, its own control token and its own bridge
store.

## Companion network images

The connector image registers only the fake network, a test network with no egress whose sign-in
completes without a real service. Use it for development and testing, not for real accounts.
A network module that needs more than the fake network ships in a companion image built `FROM`
the connector image. The companion replaces only the bridge binary at
`/usr/local/bin/peppy-connector-bridge`. It keeps the same UID, the same mounts and the
entrypoint. Point `PEPPY_CONNECTOR_IMAGE` at the companion image digest.

```dockerfile
FROM peppy-connector:local
COPY peppy-connector-bridge /usr/local/bin/peppy-connector-bridge
```

The companion's bridge must be built with the same Go toolchain, must keep the Apache-2.0 licence
policy in `bridge/check-licenses.sh`, and must not add copyleft modules to the Peppy bridge.

## Revoke and wipe

Disabling the connector in Connected apps revokes its device. The worker then logs out each
account, confirming each one, and deletes its store key. Logouts run one after another inside a
50-second budget. A revoke that cannot finish in that budget fails and is retried; the worker keeps
the store key until every logout is confirmed.

After a revoke, the bridge store cannot be reused: the key is gone, so the bridge refuses the old
store. Before you enable the connector again, stop the stack and remove the bridge store:

```sh
docker compose -f docker-compose.yml -f infra/compose/compose.connector.yml stop connector connector-bridge
docker volume rm <project>_connector-bridge-state
```

Use `docker compose ... down -v` only when you also intend to remove the worker state. Removing
the bridge store leaves the worker state in place, so a later enrollment starts with a fresh
bridge store.

## Verify

```sh
docker compose -f docker-compose.yml -f infra/compose/compose.connector.yml \
  -f infra/compose/compose.connector-build.yml config --quiet
bash infra/docker/test-connector-image.sh peppy-connector:local
```

`docker compose up --wait` reports an unhealthy `connector-bridge` (its health check is the bridge
socket). The API still starts. If Connected apps shows the connector as unavailable, check
`docker compose ps connector-bridge` and `docker compose logs connector-bridge`.

The image test checks both binaries, the non-root default user, the init layout and modes, a
bridge socket owned by `10002`, and a worker health check after restart.
