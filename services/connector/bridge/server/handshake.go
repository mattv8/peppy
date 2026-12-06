package server

import (
	"context"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/base64"
	"encoding/binary"
	"errors"
	"io"
	"log"
	"net"
	"os"
	"sort"
	"sync"
	"time"

	"golang.org/x/sys/unix"

	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

const (
	// bootTokenName is the file Rust writes in the token directory for each connection.
	bootTokenName = "boot-token"
	// maxTokenBytes bounds the token file. The token is 44 base64 characters.
	maxTokenBytes = 64
	// usedTokenLimit bounds the digests of token files Go has already read.
	usedTokenLimit = 4096
	// writeTimeout bounds each frame write.
	writeTimeout = 10 * time.Second
)

// Deadlines are variables so tests can shorten them.
var (
	// helloTimeout bounds the first frame, from the moment the connection is accepted.
	helloTimeout = 5 * time.Second
	// frameBodyTimeout bounds the rest of a frame's length prefix and body once its first byte
	// has arrived. An authenticated connection may idle between frames, but never mid-frame.
	frameBodyTimeout = 10 * time.Second
)

var (
	errNotAuthenticated = errors.New("first frame must be hello")
	errTokenRefused     = errors.New("boot token refused")
	errBadStoreKey      = errors.New("store key must be 32 bytes")
	errUnknownNetwork   = errors.New("hello names an unknown network")
)

// handle serves one connection. It sends nothing to a peer whose UID does not match. The
// connection is closed when ctx ends, which unblocks any read in progress.
func (s *Server) handle(ctx context.Context, conn *net.UnixConn) error {
	done := make(chan struct{})
	defer close(done)
	defer conn.Close()
	go func() {
		select {
		case <-ctx.Done():
			_ = conn.Close()
		case <-done:
		}
	}()
	uid, err := peerUID(conn)
	if err != nil || uid != s.cfg.PeerUID {
		return nil
	}
	sess, err := s.authenticate(ctx, conn)
	if err != nil {
		return nil
	}
	s.setActive(sess)
	defer s.setActive(nil)
	return sess.run()
}

// authenticate reads hello within helloTimeout, consumes the boot token, opens the stores and
// answers hello_ok. Any other first frame, or any failure, closes the connection silently.
func (s *Server) authenticate(ctx context.Context, conn net.Conn) (*session, error) {
	frame, err := readFrame(conn, time.Now().Add(helloTimeout))
	if err != nil {
		return nil, err
	}
	hello, ok := frame.Body.(protocol.Hello)
	if !ok {
		return nil, errNotAuthenticated
	}
	if err := s.consumeBootToken(hello.Token); err != nil {
		return nil, err
	}
	networks, err := s.sessionNetworks()
	if err != nil {
		log.Printf("bridge: network list refused the session: %v", err)
		return nil, err
	}
	key, err := decodeStoreKey(hello.StoreKey)
	if err != nil {
		return nil, err
	}
	// OpenStores takes ownership of key and zeroizes it.
	stores, err := s.cfg.OpenStores(key)
	if err != nil {
		return nil, err
	}
	enabled, descriptors, err := enabledNetworks(networks, hello.Networks)
	if err != nil {
		closeStores(stores)
		return nil, err
	}
	reply := protocol.Frame{
		ID:      newWireID(),
		ReplyTo: &frame.ID,
		Body:    protocol.HelloOk{BridgeVersion: s.cfg.BridgeVersion, Networks: descriptors},
	}
	if err := writeFrame(conn, reply); err != nil {
		closeStores(stores)
		return nil, err
	}
	var acked uint64
	if hello.AckedThrough != nil {
		acked = uint64(*hello.AckedThrough)
	}
	sess := newSession(ctx, s, conn, stores, enabled)
	sess.ackedThrough = acked
	return sess, nil
}

// sessionNetworks returns the networks for a new session: the list from NetworkList when it is set,
// otherwise the networks indexed by New.
func (s *Server) sessionNetworks() (map[string]Network, error) {
	if s.cfg.NetworkList == nil {
		return s.networks, nil
	}
	return indexNetworks(s.cfg.NetworkList())
}

// enabledNetworks returns the networks this connection runs, in id order. A nil request enables
// every network of the session.
func enabledNetworks(networks map[string]Network, requested *[]string) (map[string]Network, []protocol.NetworkDescriptor, error) {
	enabled := make(map[string]Network, len(networks))
	if requested == nil {
		for id, network := range networks {
			enabled[id] = network
		}
	} else {
		for _, id := range *requested {
			network, ok := networks[id]
			if !ok {
				return nil, nil, errUnknownNetwork
			}
			enabled[id] = network
		}
	}
	ids := make([]string, 0, len(enabled))
	for id := range enabled {
		ids = append(ids, id)
	}
	sort.Strings(ids)
	descriptors := make([]protocol.NetworkDescriptor, 0, len(ids))
	for _, id := range ids {
		descriptors = append(descriptors, descriptorOf(enabled[id]))
	}
	return enabled, descriptors, nil
}

// consumeBootToken checks the presented token against the boot-token file in the token
// directory. Go never unlinks the file; Rust removes it after every handshake attempt. The file
// is opened relative to a directory descriptor with O_NOFOLLOW and must be a regular file, owned
// by the peer UID, with one link and no permissions beyond 0440. Its digest is recorded before
// the comparison, so a file Go has read is never accepted again.
func (s *Server) consumeBootToken(presented string) error {
	data, err := readBootToken(s.cfg.TokenDir, s.cfg.PeerUID)
	defer zero(data)
	if err != nil {
		return errTokenRefused
	}
	if !s.usedTokens.add(sha256.Sum256(data)) {
		return errTokenRefused
	}
	if subtle.ConstantTimeCompare(data, []byte(presented)) != 1 {
		return errTokenRefused
	}
	return nil
}

// readBootToken returns the contents of the boot-token file under dir when it passes the
// ownership, link and type checks. The caller zeroes the result.
func readBootToken(dir string, peerUID uint32) ([]byte, error) {
	dirFD, err := unix.Open(dir, unix.O_RDONLY|unix.O_DIRECTORY|unix.O_CLOEXEC, 0)
	if err != nil {
		return nil, errTokenRefused
	}
	defer unix.Close(dirFD)
	fd, err := unix.Openat(dirFD, bootTokenName, unix.O_RDONLY|unix.O_NOFOLLOW|unix.O_CLOEXEC|unix.O_NONBLOCK, 0)
	if err != nil {
		return nil, errTokenRefused
	}
	file := os.NewFile(uintptr(fd), bootTokenName)
	defer file.Close()
	var st unix.Stat_t
	if err := unix.Fstat(fd, &st); err != nil {
		return nil, errTokenRefused
	}
	if st.Mode&unix.S_IFMT != unix.S_IFREG || st.Uid != peerUID || uint64(st.Nlink) != 1 {
		return nil, errTokenRefused
	}
	if st.Mode&0o777&^0o440 != 0 {
		return nil, errTokenRefused
	}
	data, err := io.ReadAll(io.LimitReader(file, maxTokenBytes+1))
	if err != nil || len(data) > maxTokenBytes {
		zero(data)
		return nil, errTokenRefused
	}
	return data, nil
}

// digestSet remembers up to limit digests and forgets the oldest first.
type digestSet struct {
	mu    sync.Mutex
	limit int
	seen  map[[sha256.Size]byte]struct{}
	order [][sha256.Size]byte
}

func newDigestSet(limit int) *digestSet {
	return &digestSet{limit: limit, seen: make(map[[sha256.Size]byte]struct{}, limit)}
}

// add records digest and reports false when it was already present.
func (d *digestSet) add(digest [sha256.Size]byte) bool {
	d.mu.Lock()
	defer d.mu.Unlock()
	if _, ok := d.seen[digest]; ok {
		return false
	}
	if len(d.order) >= d.limit {
		delete(d.seen, d.order[0])
		d.order = d.order[1:]
	}
	d.order = append(d.order, digest)
	d.seen[digest] = struct{}{}
	return true
}

// decodeStoreKey decodes the 32-byte store key into a new slice. The decoded buffer is zeroed.
// The returned slice belongs to the caller, which hands it to the store.
func decodeStoreKey(encoded string) ([]byte, error) {
	raw, err := base64.StdEncoding.DecodeString(encoded)
	defer zero(raw)
	if err != nil || len(raw) != 32 {
		return nil, errBadStoreKey
	}
	key := make([]byte, 32)
	copy(key, raw)
	return key, nil
}

// readFrame reads one frame. The wait for its first byte is bounded by firstByteDeadline; a zero
// value means the connection may idle there. Once the first byte arrives, the rest of the length
// prefix and the body must arrive within frameBodyTimeout, or by firstByteDeadline when that is
// earlier.
func readFrame(conn net.Conn, firstByteDeadline time.Time) (protocol.Frame, error) {
	if err := conn.SetReadDeadline(firstByteDeadline); err != nil {
		return protocol.Frame{}, err
	}
	var first [1]byte
	if _, err := io.ReadFull(conn, first[:]); err != nil {
		return protocol.Frame{}, err
	}
	restDeadline := time.Now().Add(frameBodyTimeout)
	if !firstByteDeadline.IsZero() && firstByteDeadline.Before(restDeadline) {
		restDeadline = firstByteDeadline
	}
	if err := conn.SetReadDeadline(restDeadline); err != nil {
		return protocol.Frame{}, err
	}
	var header [4]byte
	header[0] = first[0]
	if _, err := io.ReadFull(conn, header[1:]); err != nil {
		return protocol.Frame{}, err
	}
	length := binary.BigEndian.Uint32(header[:])
	if length == 0 || length > protocol.MaxFrameBytes {
		return protocol.Frame{}, protocol.ErrBadLength
	}
	body := make([]byte, length)
	defer zero(body)
	if _, err := io.ReadFull(conn, body); err != nil {
		return protocol.Frame{}, err
	}
	return protocol.Decode(body)
}

// writeFrame writes one frame with a write deadline.
func writeFrame(conn net.Conn, frame protocol.Frame) error {
	if err := conn.SetWriteDeadline(time.Now().Add(writeTimeout)); err != nil {
		return err
	}
	return protocol.WriteFrame(conn, frame)
}

func closeStores(stores Stores) {
	if stores.Close != nil {
		if err := stores.Close(); err != nil {
			log.Printf("bridge: closing stores failed")
		}
	}
}

// zero overwrites a secret buffer.
func zero(buffer []byte) {
	for i := range buffer {
		buffer[i] = 0
	}
}
