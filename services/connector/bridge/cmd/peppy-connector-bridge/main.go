// Command peppy-connector-bridge runs the connector bridge host. It listens on a Unix socket for
// the connector worker and is the only process with network egress. The built-in fake network is
// registered only when no plugins file is configured; plugin networks come from the plugins file.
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
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/networks/fake"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/host"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/launch"
	"github.com/mattv8/peppy/services/connector/bridge/registry"
	"github.com/mattv8/peppy/services/connector/bridge/server"
	"github.com/mattv8/peppy/services/connector/bridge/store"
)

const (
	bridgeVersion    = "0.1.0"
	socketFileName   = "bridge.sock"
	defaultSocketDir = "/run/peppy-connector/bridge"
	defaultTokenDir  = "/run/peppy-connector/runtime"
	defaultPluginDir = "/opt/peppy-connector/plugins"
	pluginsFileName  = "plugins.json"
	bootTimeout      = 3 * time.Minute
	envSocketDir     = "PEPPY_CONNECTOR_SOCKET_DIR"
	envTokenDir      = "PEPPY_CONNECTOR_TOKEN_DIR"
	envPeerUID       = "PEPPY_CONNECTOR_PEER_UID"
	envStateDir      = "PEPPY_CONNECTOR_STATE_DIR"
	envPluginDir     = "PEPPY_CONNECTOR_PLUGIN_DIR"
	envPluginsFile   = "PEPPY_CONNECTOR_PLUGINS_FILE"
	envFakeControl   = "PEPPY_CONNECTOR_FAKE_CONTROL" // honoured only with the peppy_fakecontrol tag
)

// config is the bridge's environment configuration. Values are never logged.
type config struct {
	socketPath  string
	tokenDir    string
	peerUID     uint32
	stateDir    string
	pluginDir   string
	pluginsFile string
}

func main() {
	if len(os.Args) > 1 && os.Args[1] == "plugin-launch" {
		err := launch.Main(os.Args[2:])
		fmt.Fprintf(os.Stderr, "plugin-launch: %v\n", err)
		os.Exit(126)
	}
	if err := launch.HardenSelf(); err != nil {
		log.Fatalf("peppy-connector-bridge: %v", err)
	}
	if err := run(); err != nil {
		log.Fatalf("peppy-connector-bridge: %v", err)
	}
}

// The host's Boundary is the server: both must agree, so this fails the build if they drift.
var _ host.Boundary = (*server.Server)(nil)

func run() error {
	cfg, err := loadConfig(os.Getenv)
	if err != nil {
		return err
	}
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	exe, err := os.Executable()
	if err != nil {
		return fmt.Errorf("locate the bridge executable: %w", err)
	}
	bootCtx, cancelBoot := context.WithTimeout(ctx, bootTimeout)
	h, err := host.New(bootCtx, host.Options{
		PluginDir:   cfg.pluginDir,
		PluginsFile: cfg.pluginsFile,
		StateDir:    cfg.stateDir,
		Executable:  exe,
	})
	cancelBoot()
	if err != nil {
		return err
	}

	// Once the host is live, it is cleaned up on every later return: stop Run, wait for it, then
	// close the host and its children. stopRun stays nil until Run starts.
	var stopRun func()
	if h != nil {
		defer func() {
			if stopRun != nil {
				stopRun()
			}
			_ = h.Close()
		}()
	}

	var fakeNetwork *fake.Network
	serverCfg := server.Config{
		SocketPath:    cfg.socketPath,
		TokenDir:      cfg.tokenDir,
		PeerUID:       cfg.peerUID,
		BridgeVersion: bridgeVersion,
		OpenStores:    openStores(cfg.stateDir, h),
	}
	if h == nil {
		fakeNetwork = fake.New()
		registry.Register(fakeNetwork)
		serverCfg.Networks = registry.All()
	} else {
		serverCfg.NetworkList = h.Networks
	}
	srv, err := server.New(serverCfg)
	if err != nil {
		return err
	}
	defer func() { _ = srv.Close() }()
	if h != nil {
		runCtx, cancelRun := context.WithCancel(ctx)
		runDone := make(chan struct{})
		go func() {
			defer close(runDone)
			h.Run(runCtx, srv)
		}()
		stopRun = func() {
			cancelRun()
			<-runDone
		}
	}
	if fakeNetwork != nil {
		if err := startFakeControl(ctx, fakeNetwork); err != nil {
			return err
		}
	}
	return srv.Serve(ctx)
}

// loadConfig reads the environment variables. The peer UID and state directory are required; the
// socket and token directories and the plugin folder and plugins file default to the layout in the
// deployment spec.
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
	pluginDir := getenv(envPluginDir)
	if pluginDir == "" {
		pluginDir = defaultPluginDir
	}
	if !filepath.IsAbs(pluginDir) {
		return config{}, fmt.Errorf("%s must be an absolute path", envPluginDir)
	}
	pluginsFile := getenv(envPluginsFile)
	if pluginsFile == "" {
		pluginsFile = filepath.Join(pluginDir, pluginsFileName)
	}
	if !filepath.IsAbs(pluginsFile) {
		return config{}, fmt.Errorf("%s must be an absolute path", envPluginsFile)
	}
	return config{
		socketPath:  filepath.Join(socketDir, socketFileName),
		tokenDir:    tokenDir,
		peerUID:     uint32(peer),
		stateDir:    stateDir,
		pluginDir:   pluginDir,
		pluginsFile: pluginsFile,
	}, nil
}

// openStores opens the host database and the account stores with the key the worker sends in
// hello. The keyring takes ownership of the key, and both stores share it; it is closed with them.
// With plugins, plugin networks go to their own stores through h.
func openStores(stateDir string, h *host.Host) func([]byte) (server.Stores, error) {
	return func(key []byte) (server.Stores, error) {
		keyring := store.NewKeyring(key)
		hostDB, err := store.OpenHostDB(stateDir, keyring)
		if err != nil {
			_ = keyring.Close()
			return server.Stores{}, err
		}
		accounts, err := store.OpenAccounts(stateDir, keyring)
		if err != nil {
			_ = hostDB.Close()
			_ = keyring.Close()
			return server.Stores{}, err
		}
		var routing *host.RoutingStore
		var accountStore network.AccountStore = accounts
		if h != nil {
			routing = h.RoutingStore(accounts, keyring)
			accountStore = routing
		}
		return server.Stores{
			Host:     hostDB,
			Accounts: accountStore,
			Close: func() error {
				var closeErr error
				if routing != nil {
					closeErr = routing.Close()
				}
				if closer, ok := accounts.(io.Closer); ok {
					closeErr = errors.Join(closeErr, closer.Close())
				}
				return errors.Join(closeErr, hostDB.Close(), keyring.Close())
			},
		}, nil
	}
}
