// Command peppy-connector-bridge runs the connector bridge host. It listens on a Unix socket for
// the connector worker and is the only process with network egress. This build registers the fake
// network only; the WhatsApp network ships from its own repository.
package main

import (
	"context"
	"errors"
	"fmt"
	"io"
	"log"
	"os"
	"os/signal"
	"path/filepath"
	"strconv"
	"syscall"

	"github.com/mattv8/peppy/services/connector/bridge/networks/fake"
	"github.com/mattv8/peppy/services/connector/bridge/registry"
	"github.com/mattv8/peppy/services/connector/bridge/server"
	"github.com/mattv8/peppy/services/connector/bridge/store"
)

const (
	bridgeVersion    = "0.1.0"
	socketFileName   = "bridge.sock"
	defaultSocketDir = "/run/peppy-connector/bridge"
	defaultTokenDir  = "/run/peppy-connector/runtime"
	envSocketDir     = "PEPPY_CONNECTOR_SOCKET_DIR"
	envTokenDir      = "PEPPY_CONNECTOR_TOKEN_DIR"
	envPeerUID       = "PEPPY_CONNECTOR_PEER_UID"
	envStateDir      = "PEPPY_CONNECTOR_STATE_DIR"
	envFakeControl   = "PEPPY_CONNECTOR_FAKE_CONTROL" // honoured only with the peppy_fakecontrol tag
)

// config is the bridge's environment configuration. Values are never logged.
type config struct {
	socketPath string
	tokenDir   string
	peerUID    uint32
	stateDir   string
}

func main() {
	if err := run(); err != nil {
		log.Fatalf("peppy-connector-bridge: %v", err)
	}
}

func run() error {
	cfg, err := loadConfig(os.Getenv)
	if err != nil {
		return err
	}
	fakeNetwork := fake.New()
	registry.Register(fakeNetwork)
	srv, err := server.New(server.Config{
		SocketPath:    cfg.socketPath,
		TokenDir:      cfg.tokenDir,
		PeerUID:       cfg.peerUID,
		BridgeVersion: bridgeVersion,
		Networks:      registry.All(),
		OpenStores:    openStores(cfg.stateDir),
	})
	if err != nil {
		return err
	}
	defer func() { _ = srv.Close() }()
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	if err := startFakeControl(ctx, fakeNetwork); err != nil {
		return err
	}
	return srv.Serve(ctx)
}

// loadConfig reads the environment variables. The peer UID and state directory are required; the
// socket and token directories default to the layout in the deployment spec.
func loadConfig(getenv func(string) string) (config, error) {
	socketDir := getenv(envSocketDir)
	if socketDir == "" {
		socketDir = defaultSocketDir
	}
	if !filepath.IsAbs(socketDir) {
		return config{}, fmt.Errorf("%s must be an absolute path", envSocketDir)
	}
	tokenDir := getenv(envTokenDir)
	if tokenDir == "" {
		tokenDir = defaultTokenDir
	}
	if !filepath.IsAbs(tokenDir) {
		return config{}, fmt.Errorf("%s must be an absolute path", envTokenDir)
	}
	peer, err := strconv.ParseUint(getenv(envPeerUID), 10, 32)
	if err != nil {
		return config{}, fmt.Errorf("%s must be a numeric user id", envPeerUID)
	}
	stateDir := getenv(envStateDir)
	if !filepath.IsAbs(stateDir) {
		return config{}, fmt.Errorf("%s must be an absolute path", envStateDir)
	}
	return config{
		socketPath: filepath.Join(socketDir, socketFileName),
		tokenDir:   tokenDir,
		peerUID:    uint32(peer),
		stateDir:   stateDir,
	}, nil
}

// openStores opens the host database and the account stores with the key the worker sends in
// hello. The keyring takes ownership of the key, and both stores share it; it is closed with them.
func openStores(stateDir string) func([]byte) (server.Stores, error) {
	return func(key []byte) (server.Stores, error) {
		keyring := store.NewKeyring(key)
		host, err := store.OpenHostDB(stateDir, keyring)
		if err != nil {
			_ = keyring.Close()
			return server.Stores{}, err
		}
		accounts, err := store.OpenAccounts(stateDir, keyring)
		if err != nil {
			_ = host.Close()
			_ = keyring.Close()
			return server.Stores{}, err
		}
		return server.Stores{
			Host:     host,
			Accounts: accounts,
			Close: func() error {
				var closeErr error
				if closer, ok := accounts.(io.Closer); ok {
					closeErr = closer.Close()
				}
				return errors.Join(closeErr, host.Close(), keyring.Close())
			},
		}, nil
	}
}
