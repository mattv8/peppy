package host

import (
	"context"

	"github.com/mattv8/peppy/services/connector/bridge/plugin/pkg"
)

// openSlots bounds how many packages are held in memory at once. A package may be up to
// pkg.MaxArchiveBytes, and every plugin relaunches at the same session boundary.
var openSlots = make(chan struct{}, 2)

// withPackage opens path behind openSlots and keeps the slot until use returns, so a package stays
// counted while it is bound or extracted. It waits for a slot until ctx ends.
func withPackage(ctx context.Context, path string, pin pkg.Pin, use func(*pkg.Package) error) error {
	select {
	case openSlots <- struct{}{}:
	case <-ctx.Done():
		return ctx.Err()
	}
	defer func() { <-openSlots }()
	p, err := pkg.Open(path, pin)
	if err != nil {
		return err
	}
	return use(p)
}
