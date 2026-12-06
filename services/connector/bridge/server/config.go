package server

import (
	"context"
	"errors"
	"fmt"
	"io/fs"
	"net"
	"os"
	"path/filepath"
	"sync"
	"syscall"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

// socketDirMode is the required mode of the directories that hold bridge.sock and boot-token.
const socketDirMode fs.FileMode = 0o750

// socketUmask leaves the socket 0660: owner and group read/write, nothing for others.
const socketUmask = 0o117

// Config configures the bridge host.
type Config struct {
	// SocketPath is the absolute path of bridge.sock. Its directory must already exist.
	SocketPath string
	// TokenDir is the absolute path of the runtime directory that holds boot-token. It is owned by
	// PeerUID and must already exist.
	TokenDir string
	// PeerUID is the only user id allowed to connect (the connector worker).
	PeerUID       uint32
	BridgeVersion string
	Networks      []Network
	// NetworkList, when non-nil, supplies the networks for each new worker session. It is called once per
	// session before hello_ok is built; Networks is then ignored. Ids must be unique; a list that fails
	// validation refuses that session (logged) and the worker reconnects.
	NetworkList func() []Network
	// OpenStores opens the host stores with the key from hello. It is called once per connection
	// and takes ownership of storeKey, which it must zeroize when it is done with it.
	OpenStores func(storeKey []byte) (Stores, error)
}

// Stores are the host stores opened for one connection.
type Stores struct {
	Host     HostDB
	Accounts AccountStore
	// Close releases the stores and the key. It may be nil.
	Close func() error
}

// Server accepts connector worker connections on one Unix socket.
type Server struct {
	cfg        Config
	listener   *net.UnixListener
	networks   map[string]Network
	replay     *idSet
	usedTokens *digestSet
	// activeMu guards active, the session being served, or nil.
	activeMu sync.Mutex
	active   *session
	// observeWrite is a test hook. It sees each media chunk frame after the writer has finished
	// with its buffer, and the buffer is already zeroed.
	observeWrite func(encoded []byte, sensitive bool)
	startupWait  time.Duration
	startupGrace time.Duration
}

// New validates the configuration, checks the socket directory and binds the socket.
func New(cfg Config) (*Server, error) {
	if !filepath.IsAbs(cfg.SocketPath) {
		return nil, errors.New("socket path must be absolute")
	}
	if cfg.OpenStores == nil {
		return nil, errors.New("OpenStores is required")
	}
	if cfg.BridgeVersion == "" {
		return nil, errors.New("bridge version is required")
	}
	networks, err := indexNetworks(cfg.Networks)
	if err != nil {
		return nil, err
	}
	if !filepath.IsAbs(cfg.TokenDir) {
		return nil, errors.New("token directory must be absolute")
	}
	if err := checkSocketDir(filepath.Dir(cfg.SocketPath)); err != nil {
		return nil, err
	}
	if err := checkTokenDir(cfg.TokenDir); err != nil {
		return nil, err
	}
	if err := removeStaleSocket(cfg.SocketPath); err != nil {
		return nil, err
	}
	listener, err := listenUnix(cfg.SocketPath)
	if err != nil {
		return nil, err
	}
	return &Server{
		cfg:        cfg,
		listener:   listener,
		networks:   networks,
		replay:     newIDSet(protocol.MaxReplayIDs),
		usedTokens: newDigestSet(usedTokenLimit),
	}, nil
}

// Serve accepts connections one at a time until ctx ends. Each connection owns the socket for
// its lifetime, so a second worker connects only after the first one has gone.
//
// Serving one connection at a time is deliberate, not a limit to lift. The host runs one worker,
// the socket's single owner, and sessions share the replay set, the token digest set and the
// stores. A second concurrent connection would need its own review of every one of those.
func (s *Server) Serve(ctx context.Context) error {
	done := make(chan struct{})
	defer close(done)
	go func() {
		select {
		case <-ctx.Done():
		case <-done:
		}
		_ = s.listener.Close()
	}()
	for {
		conn, err := s.listener.AcceptUnix()
		if err != nil {
			if ctx.Err() != nil {
				return nil
			}
			return err
		}
		if err := s.handle(ctx, conn); err != nil {
			return err
		}
	}
}

// Close stops listening. It does not end a connection that is already being served.
func (s *Server) Close() error {
	return s.listener.Close()
}

// indexNetworks maps each network's id to the network, refusing a duplicate id.
func indexNetworks(list []Network) (map[string]Network, error) {
	networks := make(map[string]Network, len(list))
	for _, network := range list {
		id := network.Descriptor().ID
		if _, dup := networks[id]; dup {
			return nil, fmt.Errorf("network %q registered twice", id)
		}
		networks[id] = network
	}
	return networks, nil
}

// checkSocketDir requires a real directory, mode 0750, owned by root or by this process.
func checkSocketDir(dir string) error {
	info, err := os.Lstat(dir)
	if err != nil {
		return fmt.Errorf("socket directory: %w", err)
	}
	if !info.IsDir() {
		return errors.New("socket directory must be a real directory, not a symlink")
	}
	if info.Mode().Perm() != socketDirMode {
		return errors.New("socket directory must have mode 0750")
	}
	owner, err := ownerUID(info)
	if err != nil {
		return err
	}
	if owner != 0 && owner != uint32(os.Geteuid()) {
		return errors.New("socket directory has an unexpected owner")
	}
	return nil
}

// checkTokenDir requires a real directory with mode 0750. The token file's owner, not the
// directory's, is checked against the peer UID when the token is read.
func checkTokenDir(dir string) error {
	info, err := os.Lstat(dir)
	if err != nil {
		return fmt.Errorf("token directory: %w", err)
	}
	if !info.IsDir() {
		return errors.New("token directory must be a real directory, not a symlink")
	}
	if info.Mode().Perm() != socketDirMode {
		return errors.New("token directory must have mode 0750")
	}
	return nil
}

// removeStaleSocket removes a leftover socket owned by this process. Anything else is refused.
func removeStaleSocket(path string) error {
	info, err := os.Lstat(path)
	if errors.Is(err, fs.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	if info.Mode().Type() != fs.ModeSocket {
		return errors.New("socket path is occupied by something that is not a socket")
	}
	owner, err := ownerUID(info)
	if err != nil {
		return err
	}
	if owner != uint32(os.Geteuid()) {
		return errors.New("stale socket has an unexpected owner")
	}
	return os.Remove(path)
}

func listenUnix(path string) (*net.UnixListener, error) {
	previous := syscall.Umask(socketUmask)
	listener, err := net.ListenUnix("unix", &net.UnixAddr{Name: path, Net: "unix"})
	syscall.Umask(previous)
	if err != nil {
		return nil, fmt.Errorf("listen: %w", err)
	}
	info, err := os.Lstat(path)
	if err != nil || info.Mode().Type() != fs.ModeSocket {
		_ = listener.Close()
		return nil, errors.New("socket was not created as a socket")
	}
	owner, err := ownerUID(info)
	if err != nil || owner != uint32(os.Geteuid()) {
		_ = listener.Close()
		return nil, errors.New("socket has an unexpected owner")
	}
	return listener, nil
}

func ownerUID(info fs.FileInfo) (uint32, error) {
	stat, ok := info.Sys().(*syscall.Stat_t)
	if !ok {
		return 0, errors.New("file owner is unavailable on this platform")
	}
	return stat.Uid, nil
}
