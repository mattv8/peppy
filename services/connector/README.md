# Connector worker

The connector worker links a self-hosted Peppy server to external messaging networks. It is
experimental. It runs as a separate service on the server's internal Docker network, is off by
default, and publishes no port. The hosted service does not support connectors in this release.

The worker is two processes, normally built together but selected separately at deployment:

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

The worker needs a server that verifies owner-authored events, an accepted registration from the
vault owner, and a version 2 `network_records_capability` from every non-revoked vault device.
Update the server, worker, bridge, and vault devices together, then unlock each device so it can
publish its capability. While any requirement is missing, the worker continues vault sync but
keeps network login, message processing, and sends paused.

For an existing connector, wait for the updated devices to sync. Then as the vault owner, open
**Settings → Connected apps**, choose **Finish setup**, and confirm the custody prompt. This
reauthorizes the enrolled connector without creating another device. Older registrations cannot
authorize live work. The upgrade retains legacy records and attachment references in encrypted
storage; they may be absent from the active view until compatible records are received.

## Enable the overlay

Pass the root `docker-compose.yml` first, then the overlay:

```sh
docker compose -f docker-compose.yml -f infra/compose/compose.connector.yml up -d
```

For production set `PEPPY_CONNECTOR_CORE_IMAGE` to a trusted core image digest and
`PEPPY_CONNECTOR_BRIDGE_IMAGE` to the bridge image digest (`registry/name@sha256:…`).
Compose checks neither provenance nor digest syntax: verify both references yourself. Do not
use mutable tags. Core selection never uses the bridge or legacy variable. Compose requires
an explicit nonempty core reference, including when using the local build overlay.

The worker is published as the signed community image
`hub.docker.visnovsky.us/library/peppy-connector`, with an immutable `sha-<commit>` tag,
`edge`, and stable version tags. Network plugins such as WhatsApp run inside its bridge; see
[Network plugins](#network-plugins). Their packages and the desktop plugins come from the releases of
[mattv8/peppy-plugins](https://github.com/mattv8/peppy-plugins/releases).

Migrating from `PEPPY_CONNECTOR_IMAGE`: set the core to the independently verified Peppy core
image, and set the bridge to the previously used image after verifying it. The legacy variable
is accepted only as a bridge fallback when the new bridge variable is unset or empty. Without the
build overlay, Compose rejects the configuration if neither bridge variable has a value. Remove
the legacy setting after migration.

If you return to the old Compose file, restore its single `PEPPY_CONNECTOR_IMAGE` setting. That
layout uses the same image for the initializer, worker, and bridge, so it requires an image
trusted with core secrets.

An older bridge cannot open a store upgraded to a newer bridge schema. Keep the store and key if a
downgrade fails. Removing either would lose the durable send history and pending cleanup state.

To build the image locally, add the build overlay. It supplies `peppy-connector:local` for all
connector services, so no bridge image variable is needed:

```sh
PEPPY_CONNECTOR_CORE_IMAGE=peppy-connector:local \
  docker compose -f docker-compose.yml -f infra/compose/compose.connector.yml \
  -f infra/compose/compose.connector-build.yml build
```

Build and test the image on its own with `just connector-image` and `just connector-image-test`,
or `bash infra/docker/test-connector-image.sh peppy-connector:local`. To test separate artifacts,
pass core and bridge image references as the first and second arguments respectively.

Without the overlay, the server does not advertise connectors. The server enables them only when
`PEPPY_CONNECTOR_WORKER_URL` is set, which the overlay sets to `http://connector:8092/`.

## Network plugins

Network plugins are optional. Put plugin packages and `plugins.json` in one folder on the Docker
host, for example `/srv/peppy/plugins`, and set `PEPPY_CONNECTOR_PLUGIN_HOST_DIR` to it before you
run `up -d`. The value must be an absolute path or start with `./`; a bare name is read as a named
volume. Compose mounts that folder read-only at `/opt/peppy-connector/plugins` in
`connector-bridge`. If the variable is unset, the mount is an empty volume and no plugins load.
Compose sets `PEPPY_CONNECTOR_PLUGIN_DIR` for the bridge. The bridge defaults
`PEPPY_CONNECTOR_PLUGINS_FILE` to `<plugin dir>/plugins.json`, so you set neither.

`plugins.json` is schema 1. Unknown fields are rejected, the file lists at most 16 plugins, and
plugin ids and networks must be unique. Each entry is one of two kinds:

- `file` entry: `{ "file": "<package>.zip", "sha256": "<64 hex>" }`. The package must hash to
  `sha256`. It does not update. To change it, replace the file and its hash.
- `url` entry:
  `{ "id": "pro.peppy.whatsapp", "url": "https://github.com/mattv8/peppy-plugins#whatsapp", "network": "whatsapp", "publisherKey": "keys/peppy-plugins.pub" }`.
  The URL form is `https://github.com/<owner>/<repo>#<package>`. The bridge fetches signed releases
  from `url` and verifies them with `publisherKey`, a PEM `PUBLIC KEY` for ECDSA P-256. The
  package's `id` must match. `network` is required and names the network the plugin serves. The
  first install binds the plugin to that network. Optional fields are `updates` (`auto`, the default,
  or `off`) and `version`, which pins the first install.

Ids and networks must be unique across entries. To change a plugin's network later, remove its state
folder, `/var/lib/peppy-connector-bridge/plugins/<id>/`. Until then the bridge leaves the plugin out.

Paths in `file` and `publisherKey` are relative to the plugin folder. They must not contain `..` or
be symlinks. Files must be readable by UID 10002, the bridge user, and its directories must be
traversable by that user. For example, `chmod -R a+rX <plugin folder>`.

Plugin updates stay within the major version first installed. A failed update rolls back to the last
version that ran well, when there is one. To move to a new major version, set `version` to a release
of that major and restart the bridge. With `updates` set to `off`, the bridge never fetches a newer
release, not even to recover at startup when the installed version fails to start; it keeps retrying
the installed version.

Residual risk: the bridge state volume holds the anti-rollback record, so keep it private. After the
first install, remove or raise a `version` pin.

| Setting | Where | Meaning |
| --- | --- | --- |
| `PEPPY_CONNECTOR_PLUGIN_HOST_DIR` | Host environment, read by Compose | Host folder: an absolute path, for example `/srv/peppy/plugins`, or one starting with `./`. Compose mounts it read-only at the path below. |
| `PEPPY_CONNECTOR_PLUGIN_DIR` | Bridge, fixed in the overlay | `/opt/peppy-connector/plugins`, the folder inside the bridge. |
| `PEPPY_CONNECTOR_PLUGINS_FILE` | Bridge | Path to `plugins.json`. Default `<plugin dir>/plugins.json`. |
| `PEPPY_CONNECTOR_BRIDGE_MEMORY` | Host environment, read by Compose | Memory limit for the bridge container, default `1536m`. |
| `PEPPY_CONNECTOR_BRIDGE_PIDS` | Host environment, read by Compose | Process limit for the bridge container, default `1024`. Plugins share a limit of 512 processes and threads between them, so keep this setting well above 512. |

The bridge keeps each plugin's files under `/var/lib/peppy-connector-bridge/plugins/<id>/` in the
`connector-bridge-state` volume: downloaded packages, update state, a fresh extraction for each
launch, account databases, and a temporary home. Each plugin executes from a sealed in-memory copy
of its verified program, so `/tmp` (`noexec`) does not affect it. A kernel or security policy that
refuses executable memfds, such as `vm.memfd_noexec=2`, makes plugin launch fail closed. The error
names that setting.

Landlock is required. Plugins run only where the Linux Landlock filesystem fence can be applied: Linux
5.13 or newer, with `landlock` in the kernel's active LSM list. Docker's default seccomp profile
allows it. Without the fence, the bridge logs `plugin fence unavailable: …` at boot and leaves every
plugin out. The fence is required because plugins share the bridge's user, and it keeps them from the
bridge's sockets and secrets. A seccomp filter adds a second guard: it blocks file-mode and ownership
changes by path, path-based truncation, and signals to other processes.

With no plugins file, the bridge behaves as before and registers only the built-in fake network.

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
| `connector-bridge` | 1536 MiB (`PEPPY_CONNECTOR_BRIDGE_MEMORY`) | 1024 (`PEPPY_CONNECTOR_BRIDGE_PIDS`) |

## Volumes and permissions

| Volume | Mounted at | Owner, mode | Used by |
| --- | --- | --- | --- |
| `connector-state` | `/var/lib/peppy-connector` | 10001, 0700 | Worker state: lock, storage key, vault databases. |
| `connector-control` | `/run/peppy-connector-control` | root, 0755 | Holds `control-token` (10001, 0400). Read-only for the server and the worker. |
| `connector-socket` | `/run/peppy-connector/bridge` | 10002:10100, 0750 | Holds `bridge.sock` (0660). |
| `connector-token` | `/run/peppy-connector/runtime` | 10001:10100, 0750 | The worker writes `boot-token` (0440) per connection, then removes it. The bridge reads it. |
| `connector-bridge-state` | `/var/lib/peppy-connector-bridge` | 10002, 0700 | Bridge encrypted store. Only the bridge has access. |
| `connector-plugins` | `/opt/peppy-connector/plugins` | root, 0755 (empty); or your host folder | Plugin packages and `plugins.json`. Read-only in the bridge. |

The initializer uses the core image as root with both state volumes and all shared volumes
mounted; trust it with their contents. The shared group `10100` lets the two containers use the socket and the token directory. Each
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
| `PEPPY_CONNECTOR_PLUGIN_DIR` | `/opt/peppy-connector/plugins` | Read-only plugin folder in the bridge. See [Network plugins](#network-plugins). |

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
Real networks run as [network plugins](#network-plugins). A network module can also ship in a
companion image built `FROM` the connector image. The companion replaces only the bridge binary at
`/usr/local/bin/peppy-connector-bridge`. It keeps the same UID, the same mounts and the
entrypoint. Point `PEPPY_CONNECTOR_BRIDGE_IMAGE` at the companion digest, not
`PEPPY_CONNECTOR_CORE_IMAGE`. A companion can replace any binary in its own image; selecting it
only for the bridge prevents those replacements from running as the worker or initializer.
This separation does not make an untrusted bridge safe: it receives the bridge store key and
network message plaintext for its operation and has egress, so a malicious bridge can disclose
them. Socket authentication and the encrypted store do not protect against the bridge itself.

```dockerfile
FROM peppy-connector:local
COPY peppy-connector-bridge /usr/local/bin/peppy-connector-bridge
```

The companion's bridge must be built with the same Go toolchain, must keep the Apache-2.0 licence
policy in `bridge/check-licenses.sh`, and must not add copyleft modules to the Peppy bridge.

## Revoke and wipe

Disabling the connector in Connected apps revokes its device. The worker requests logout for
each account it has recorded and waits for a matching bridge confirmation, within a 50-second
budget. A failed cleanup is retried. The worker can retire the key after cleanup of its local
inventory; this does not establish that it found every provider session or that the provider
finished cancelling all in-progress logins.

Before wiping the bridge store, confirm that cleanup has completed and independently verify that
the provider sessions are disconnected. If either is uncertain, retain the store and any
remaining key material for recovery. Once the key is retired, the old bridge store cannot be
reused. Before enabling again, identify the exact Compose project used to start this deployment
(including any `-p` override), set `CONNECTOR_PROJECT` to that verified name, and use the same
project and deployment overlays throughout. The following uses the root and connector overlays:

```sh
export CONNECTOR_PROJECT=<verified-project-name>
docker compose -p "$CONNECTOR_PROJECT" -f docker-compose.yml -f infra/compose/compose.connector.yml config --format json
docker compose -p "$CONNECTOR_PROJECT" -f docker-compose.yml -f infra/compose/compose.connector.yml ps --all
docker volume ls --filter "label=com.docker.compose.project=$CONNECTOR_PROJECT" --filter label=com.docker.compose.volume=connector-bridge-state
```

Inspect the output, confirm the project and exact bridge volume belong to this connector, and
set `CONNECTOR_BRIDGE_VOLUME` to the exact listed name. Inspect its labels before stopping or
removing anything:

```sh
export CONNECTOR_BRIDGE_VOLUME=<verified-volume-name>
docker volume inspect "$CONNECTOR_BRIDGE_VOLUME"
docker compose -p "$CONNECTOR_PROJECT" -f docker-compose.yml -f infra/compose/compose.connector.yml stop connector connector-bridge
docker compose -p "$CONNECTOR_PROJECT" -f docker-compose.yml -f infra/compose/compose.connector.yml rm -f connector-bridge connector-state-init
docker volume rm "$CONNECTOR_BRIDGE_VOLUME"
```

This removes only the bridge store, leaving worker state and
server PostgreSQL and object-store volumes intact. Never use `docker compose down -v` for
connector cleanup: it also removes shared server volumes. A later enrollment starts with a fresh
bridge store.

## Backup and SQL downgrade

The ordinary Peppy backup covers server PostgreSQL and object storage, not connector custody:
it does not back up the connector worker state, control token, bridge store, or their keys.
Plan separate protected custody and recovery for that state; a server backup alone is not a
connector recovery procedure.

Before applying the connector SQL down migration, keep the current API and worker running while
disabling connectors and wait for revocations, logouts and all cleanup obligations to be
acknowledged. Pending jobs, operations, cleanup, or active connector devices block the migration.
Run the downgrade using a fully privileged schema role able to lock the relevant tables and
inspect all rows without row-security filtering. An RLS-limited role fails closed. Follow the
database backup and recovery runbook before a downgrade. SQL downgrade is separate from image
rollback; do not roll images back first and thereby disable the cleanup machinery.

## Verify

```sh
PEPPY_CONNECTOR_CORE_IMAGE=peppy-connector:local \
  docker compose -f docker-compose.yml -f infra/compose/compose.connector.yml \
  -f infra/compose/compose.connector-build.yml config --quiet
bash infra/docker/test-connector-image.sh peppy-connector:local
```

`docker compose up --wait` reports an unhealthy `connector-bridge` (its health check is the bridge
socket). The API still starts. If Connected apps shows the connector as unavailable, check
`docker compose ps connector-bridge` and `docker compose logs connector-bridge`.

The image test checks both binaries, the non-root default user, the init layout and modes, a
bridge socket owned by `10002`, and a worker health check after restart.
