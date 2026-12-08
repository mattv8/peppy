# Google Messages link

This Go module builds the Android bridge for the Google Messages link. Trusted
release builds always include it: both the direct APK and the Play AAB. Local
sideload builds opt in with `-PpeppyGoogleMessagesLink=true`.

## Pins

- libgm: `go.mau.fi/mautrix-gmessages v0.2611.0`
- gomobile and gobind: `golang.org/x/mobile v0.0.0-20261011034528-197770444867`
- private patch SHA-256: recorded in `upstream-safety.patch.sha256`; verify with `shasum -a 256 -c upstream-safety.patch.sha256`
- backported from upstream commit `fd59202d5b5c` (newer than the pin): the add and remove RCS group participant RPCs, as new files in the patch (`pkg/libgm/gmproto/rcsgroup.proto`, `rcsgroup.pb.go`, `pkg/libgm/rcsgroup.go`, `rcsgroup_test.go`). No `LeaveRCSGroup`.
- protoc: `protoc v34.1` (`libprotoc 34.1`; the generated headers record `protoc v7.34.1`), from the protobuf release `v34.1`, asset `protoc-34.1-osx-aarch_64.zip` (the arm64 Mac build used here; choose the matching asset for other hosts).
- protoc-gen-go: `google.golang.org/protobuf/cmd/protoc-gen-go v1.36.11`

Regenerate `rcsgroup.pb.go` only after editing `rcsgroup.proto`, into a scratch
toolchain, never system-wide. Then rebuild `upstream-safety.patch` with the new
file hunks and refresh `upstream-safety.patch.sha256`:

```sh
TOOLS=/path/to/scratch/tools
GOBIN="$TOOLS/bin" go install google.golang.org/protobuf/cmd/protoc-gen-go@v1.36.11
cd build/third_party/mautrix-gmessages/pkg/libgm/gmproto
PATH="$TOOLS/protoc/bin:$TOOLS/bin:$PATH" protoc --go_out=. --go_opt=paths=source_relative rcsgroup.proto
```

## Commands

```sh
./prepare-libgm.sh
go test -race ./...
go vet ./...
./build-aar.sh
```

`prepare-libgm.sh` copies the pinned upstream source into `build/third_party`,
checks and applies the private safety patch, and verifies the resulting tree.

Peppy's Go code is Apache-2.0. The private patch contains AGPL-3.0-or-later
libgm source excerpts; any binary linking libgm is AGPL-3.0-covered.
