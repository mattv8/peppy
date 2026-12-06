//go:build linux

package launch

import (
	"crypto/sha256"
	"crypto/subtle"
	"encoding/hex"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"runtime"
	"syscall"
	"unsafe"

	"golang.org/x/sys/unix"
)

func HardenSelf() error {
	if err := unix.Prctl(unix.PR_SET_DUMPABLE, 0, 0, 0, 0); err != nil {
		return fmt.Errorf("set dumpable: %w", err)
	}
	return nil
}

func ProbeFence() FenceStatus {
	abi, _, errno := unix.Syscall(unix.SYS_LANDLOCK_CREATE_RULESET, 0, 0, unix.LANDLOCK_CREATE_RULESET_VERSION)
	if errno != 0 {
		return FenceStatus{Reason: errno.Error()}
	}
	if abi == 0 {
		return FenceStatus{Reason: "invalid Landlock ABI"}
	}
	return FenceStatus{Applied: true, ABI: int(abi)}
}

func fenceAttr(abi int) (unix.LandlockRulesetAttr, uintptr) {
	handled := uint64(unix.LANDLOCK_ACCESS_FS_EXECUTE | unix.LANDLOCK_ACCESS_FS_WRITE_FILE | unix.LANDLOCK_ACCESS_FS_READ_FILE | unix.LANDLOCK_ACCESS_FS_READ_DIR | unix.LANDLOCK_ACCESS_FS_REMOVE_DIR | unix.LANDLOCK_ACCESS_FS_REMOVE_FILE | unix.LANDLOCK_ACCESS_FS_MAKE_CHAR | unix.LANDLOCK_ACCESS_FS_MAKE_DIR | unix.LANDLOCK_ACCESS_FS_MAKE_REG | unix.LANDLOCK_ACCESS_FS_MAKE_SOCK | unix.LANDLOCK_ACCESS_FS_MAKE_FIFO | unix.LANDLOCK_ACCESS_FS_MAKE_BLOCK | unix.LANDLOCK_ACCESS_FS_MAKE_SYM)
	if abi >= 2 {
		handled |= unix.LANDLOCK_ACCESS_FS_REFER
	}
	if abi >= 3 {
		handled |= unix.LANDLOCK_ACCESS_FS_TRUNCATE
	}
	if abi >= 5 {
		handled |= unix.LANDLOCK_ACCESS_FS_IOCTL_DEV
	}
	attr := unix.LandlockRulesetAttr{Handled_access_fs: handled}
	size := uintptr(8)
	if abi >= 4 {
		size = 16
	}
	if abi >= 6 {
		attr.Scoped = unix.LANDLOCK_SCOPE_SIGNAL | unix.LANDLOCK_SCOPE_ABSTRACT_UNIX_SOCKET
		size = 24
	}
	return attr, size
}

func openFenceDir(path string) (int, error) {
	fd, err := unix.Open(path, unix.O_PATH|unix.O_NOFOLLOW|unix.O_DIRECTORY|unix.O_CLOEXEC, 0)
	if err != nil {
		return -1, fmt.Errorf("open fence directory %s: %w", path, err)
	}
	var stat unix.Stat_t
	if err = unix.Fstat(fd, &stat); err == nil && stat.Uid != uint32(os.Geteuid()) {
		err = fmt.Errorf("owner differs from effective UID")
	}
	if err == nil {
		var resolved string
		resolved, err = os.Readlink(fmt.Sprintf("/proc/self/fd/%d", fd))
		if err == nil && resolved != filepath.Clean(path) {
			err = fmt.Errorf("resolved path differs from requested path")
		}
	}
	if err != nil {
		unix.Close(fd)
		return -1, fmt.Errorf("validate fence directory %s: %w", path, err)
	}
	return fd, nil
}

var probeFence = ProbeFence

func ApplyFence(runDir, accountsDir, tmpDir string) (FenceStatus, error) {
	status := probeFence()
	if !status.Applied {
		return status, nil
	}
	abi := status.ABI
	dirs := make(map[string]int)
	for _, path := range []string{runDir, accountsDir, tmpDir} {
		fd, err := openFenceDir(path)
		if err != nil {
			for _, opened := range dirs {
				unix.Close(opened)
			}
			return FenceStatus{}, err
		}
		if old, exists := dirs[path]; exists {
			unix.Close(old)
		}
		dirs[path] = fd
	}
	defer func() {
		for _, fd := range dirs {
			unix.Close(fd)
		}
	}()
	attr, size := fenceAttr(abi)
	fd, _, errno := unix.Syscall(unix.SYS_LANDLOCK_CREATE_RULESET, uintptr(unsafe.Pointer(&attr)), size, 0)
	if errno != 0 {
		return FenceStatus{}, fmt.Errorf("create landlock ruleset: %w", errno)
	}
	defer unix.Close(int(fd))
	read := uint64(unix.LANDLOCK_ACCESS_FS_READ_FILE | unix.LANDLOCK_ACCESS_FS_READ_DIR)
	write := read | unix.LANDLOCK_ACCESS_FS_WRITE_FILE | unix.LANDLOCK_ACCESS_FS_REMOVE_FILE | unix.LANDLOCK_ACCESS_FS_MAKE_REG
	if abi >= 3 {
		write |= unix.LANDLOCK_ACCESS_FS_TRUNCATE
	}
	groups := []struct {
		paths  []string
		rights uint64
	}{
		{[]string{runDir, "/lib", "/lib64", "/usr/lib"}, read | unix.LANDLOCK_ACCESS_FS_EXECUTE},
		{[]string{"/usr", "/etc/ld.so.cache", "/etc/ssl", "/etc/ca-certificates", "/usr/share/ca-certificates", "/etc/resolv.conf", "/etc/hosts", "/etc/nsswitch.conf", "/etc/localtime", "/usr/share/zoneinfo", "/proc/self", "/sys/kernel/mm/transparent_hugepage", "/sys/fs/cgroup", "/dev/urandom"}, read},
		{[]string{accountsDir, tmpDir}, write}, {[]string{"/dev/null"}, unix.LANDLOCK_ACCESS_FS_READ_FILE | unix.LANDLOCK_ACCESS_FS_WRITE_FILE},
	}
	for _, group := range groups {
		for _, path := range group.paths {
			pathFD, trusted := dirs[path]
			var err error
			if !trusted {
				pathFD, err = unix.Open(path, unix.O_PATH|unix.O_CLOEXEC, 0)
				if errors.Is(err, unix.ENOENT) {
					continue
				}
				if err != nil {
					return FenceStatus{}, fmt.Errorf("open fence path %s: %w", path, err)
				}
			}
			var stat unix.Stat_t
			err = unix.Fstat(pathFD, &stat)
			if err != nil {
				if !trusted {
					unix.Close(pathFD)
				}
				return FenceStatus{}, fmt.Errorf("stat fence path %s: %w", path, err)
			}
			rights := group.rights
			if stat.Mode&unix.S_IFMT != unix.S_IFDIR {
				rights &= unix.LANDLOCK_ACCESS_FS_EXECUTE | unix.LANDLOCK_ACCESS_FS_READ_FILE | unix.LANDLOCK_ACCESS_FS_WRITE_FILE | unix.LANDLOCK_ACCESS_FS_TRUNCATE | unix.LANDLOCK_ACCESS_FS_IOCTL_DEV
			}
			rule := unix.LandlockPathBeneathAttr{Allowed_access: rights, Parent_fd: int32(pathFD)}
			_, _, e := unix.Syscall6(unix.SYS_LANDLOCK_ADD_RULE, fd, unix.LANDLOCK_RULE_PATH_BENEATH, uintptr(unsafe.Pointer(&rule)), 0, 0, 0)
			if !trusted {
				unix.Close(pathFD)
			}
			if e != 0 {
				return FenceStatus{}, fmt.Errorf("add fence path %s: %w", path, e)
			}
		}
	}
	_, _, errno = unix.Syscall(unix.SYS_LANDLOCK_RESTRICT_SELF, fd, 0, 0)
	if errno != 0 {
		return FenceStatus{}, fmt.Errorf("restrict landlock: %w", errno)
	}
	return FenceStatus{Applied: true, ABI: int(abi)}, nil
}

type requiredFlag struct {
	value string
	set   bool
}

func (f *requiredFlag) String() string { return f.value }
func (f *requiredFlag) Set(value string) error {
	if f.set {
		return fmt.Errorf("duplicate flag")
	}
	f.set, f.value = true, value
	return nil
}

// maxProgramSize matches pkg.MaxServerFile without coupling launch to pkg.
const maxProgramSize = 160 * 1024 * 1024

// RLIMIT_NPROC counts all tasks owned by the plugin's UID, including the bridge.
var maxProcesses uint64 = 512

func sealedProgram(source *os.File, expectedHash string) (_ *os.File, err error) {
	fd, err := unix.MemfdCreate("peppy-plugin", unix.MFD_CLOEXEC|unix.MFD_ALLOW_SEALING|unix.MFD_EXEC)
	if errors.Is(err, unix.EINVAL) {
		fd, err = unix.MemfdCreate("peppy-plugin", unix.MFD_CLOEXEC|unix.MFD_ALLOW_SEALING)
	}
	if err != nil {
		return nil, fmt.Errorf("create executable memfd (check vm.memfd_noexec): %w", err)
	}
	snapshot := os.NewFile(uintptr(fd), "peppy-plugin")
	defer func() {
		if err != nil {
			snapshot.Close()
		}
	}()
	digest := sha256.New()
	if _, err = io.Copy(io.MultiWriter(snapshot, digest), io.LimitReader(source, maxProgramSize)); err != nil {
		return nil, fmt.Errorf("copy program into memfd: %w", err)
	}
	var extra [1]byte
	if n, readErr := io.ReadFull(source, extra[:]); n != 0 {
		return nil, fmt.Errorf("program exceeds %d bytes", maxProgramSize)
	} else if readErr != io.EOF {
		return nil, fmt.Errorf("check program size: %w", readErr)
	}
	expected, err := hex.DecodeString(expectedHash)
	if err != nil || subtle.ConstantTimeCompare(digest.Sum(nil), expected) != 1 {
		return nil, fmt.Errorf("program SHA-256 mismatch")
	}
	const seals = unix.F_SEAL_SHRINK | unix.F_SEAL_GROW | unix.F_SEAL_WRITE | unix.F_SEAL_SEAL
	if _, err = unix.FcntlInt(snapshot.Fd(), unix.F_ADD_SEALS, seals); err != nil {
		return nil, fmt.Errorf("seal program memfd: %w", err)
	}
	actual, err := unix.FcntlInt(snapshot.Fd(), unix.F_GET_SEALS, 0)
	if err != nil {
		return nil, fmt.Errorf("verify program memfd seals: %w", err)
	}
	if actual&seals != seals {
		return nil, fmt.Errorf("program memfd missing seals")
	}
	var stat unix.Stat_t
	if err = unix.Fstat(fd, &stat); err != nil {
		return nil, fmt.Errorf("stat program memfd: %w", err)
	}
	if stat.Size > maxProgramSize {
		return nil, fmt.Errorf("sealed program exceeds %d bytes", maxProgramSize)
	}
	// A same-UID process could reach the memfd through procfs before sealing.
	// Rehash the now-immutable bytes so the executed snapshot is verified.
	sealedDigest := sha256.New()
	if _, err = io.Copy(sealedDigest, io.NewSectionReader(snapshot, 0, stat.Size)); err != nil {
		return nil, fmt.Errorf("hash sealed program: %w", err)
	}
	if subtle.ConstantTimeCompare(sealedDigest.Sum(nil), expected) != 1 {
		return nil, fmt.Errorf("sealed program SHA-256 mismatch")
	}
	if stat.Mode&0100 == 0 {
		if err = unix.Fchmod(fd, 0500); err != nil {
			return nil, fmt.Errorf("make program memfd executable (check vm.memfd_noexec): %w", err)
		}
	}
	return snapshot, nil
}

func Main(args []string) (result error) {
	if err := os.WriteFile("/proc/self/oom_score_adj", []byte("500"), 0); err != nil {
		fmt.Fprintf(os.Stderr, "set oom_score_adj: %v\n", err)
	}
	hardenErr := HardenSelf()
	defer func() {
		if result != nil {
			record := []byte("SETUP:" + result.Error())
			if errors.Is(result, ErrProgramFormat) {
				record = []byte("FORMAT:invalid executable format")
			}
			if len(record) > 512 {
				record = record[:512]
			}
			_, _ = unix.Write(4, record)
		}
	}()
	if hardenErr != nil {
		return fmt.Errorf("harden launcher: %w", hardenErr)
	}
	if _, err := unix.FcntlInt(4, unix.F_SETFD, unix.FD_CLOEXEC); err != nil {
		return fmt.Errorf("set status pipe close-on-exec: %w", err)
	}
	flags := flag.NewFlagSet("plugin-launch", flag.ContinueOnError)
	flags.SetOutput(io.Discard)
	var program, hash, runDir, accounts, tmp requiredFlag
	flags.Var(&program, "program", "")
	flags.Var(&hash, "sha256", "")
	flags.Var(&runDir, "run-dir", "")
	flags.Var(&accounts, "accounts-dir", "")
	flags.Var(&tmp, "tmp-dir", "")
	if err := flags.Parse(args); err != nil {
		return fmt.Errorf("parse flags: %w", err)
	}
	if flags.NArg() != 0 {
		return fmt.Errorf("unexpected arguments")
	}
	if !program.set || !hash.set || !runDir.set || !accounts.set || !tmp.set {
		return fmt.Errorf("missing required flags")
	}
	if err := validateLaunch(Spec{Program: program.value, SHA256: hash.value, RunDir: runDir.value, AccountsDir: accounts.value, TmpDir: tmp.value}); err != nil {
		return fmt.Errorf("validate flags: %w", err)
	}
	runtime.LockOSThread()
	fd, err := unix.Open(program.value, unix.O_RDONLY|unix.O_CLOEXEC|unix.O_NOFOLLOW, 0)
	if err != nil {
		return fmt.Errorf("open program: %w", err)
	}
	file := os.NewFile(uintptr(fd), program.value)
	defer file.Close()
	var stat unix.Stat_t
	if err := unix.Fstat(fd, &stat); err != nil {
		return fmt.Errorf("stat program: %w", err)
	}
	if stat.Mode&unix.S_IFMT != unix.S_IFREG {
		return fmt.Errorf("program is not a regular file")
	}
	resolved, err := os.Readlink(fmt.Sprintf("/proc/self/fd/%d", fd))
	if err != nil {
		return fmt.Errorf("resolve program: %w", err)
	}
	if !inside(filepath.Clean(runDir.value), resolved) {
		return fmt.Errorf("resolved program outside run directory")
	}
	snapshot, err := sealedProgram(file, hash.value)
	if err != nil {
		return fmt.Errorf("prepare program: %w", err)
	}
	defer snapshot.Close()
	if err := file.Close(); err != nil {
		return fmt.Errorf("close original program: %w", err)
	}
	fd = int(snapshot.Fd())
	for _, limit := range []struct {
		resource int
		value    uint64
	}{{unix.RLIMIT_CORE, 0}, {unix.RLIMIT_NOFILE, 4096}, {unix.RLIMIT_NPROC, maxProcesses}} {
		if err := unix.Setrlimit(limit.resource, &unix.Rlimit{Cur: limit.value, Max: limit.value}); err != nil {
			return fmt.Errorf("set rlimit %d: %w", limit.resource, err)
		}
	}
	if err := unix.Prctl(unix.PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0); err != nil {
		return fmt.Errorf("set no new privileges: %w", err)
	}
	status, err := ApplyFence(runDir.value, accounts.value, tmp.value)
	if err != nil {
		return fmt.Errorf("filesystem fence unavailable: %w; plugins need Linux Landlock", err)
	}
	if !status.Applied {
		return fmt.Errorf("filesystem fence unavailable: %s; plugins need Linux Landlock", status.Reason)
	}
	if err := installSeccomp(); err != nil {
		return fmt.Errorf("install plugin seccomp filter: %w", err)
	}
	argv := []string{program.value}
	env := []string{"PATH=/usr/bin:/bin", "HOME=" + tmp.value, "TMPDIR=" + tmp.value, "PEPPY_PLUGIN_API=1"}
	path, err := unix.BytePtrFromString("")
	if err != nil {
		return fmt.Errorf("exec path: %w", err)
	}
	argp, err := syscall.SlicePtrFromStrings(argv)
	if err != nil {
		return fmt.Errorf("exec argv: %w", err)
	}
	envp, err := syscall.SlicePtrFromStrings(env)
	if err != nil {
		return fmt.Errorf("exec environment: %w", err)
	}
	if n, err := unix.Write(4, []byte(execMarker)); err != nil {
		return fmt.Errorf("write exec marker: %w", err)
	} else if n != len(execMarker) {
		return fmt.Errorf("write exec marker: short write")
	}
	_, _, errno := unix.Syscall6(unix.SYS_EXECVEAT, uintptr(fd), uintptr(unsafe.Pointer(path)), uintptr(unsafe.Pointer(&argp[0])), uintptr(unsafe.Pointer(&envp[0])), unix.AT_EMPTY_PATH, 0)
	if errno == unix.ENOEXEC || errno == unix.ELIBBAD {
		return fmt.Errorf("%w: execveat: %w", ErrProgramFormat, errno)
	}
	return fmt.Errorf("execveat memfd (check vm.memfd_noexec): %w", errno)
}
