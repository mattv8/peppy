//go:build !peppy_fakecontrol

package main

import (
	"context"

	"github.com/mattv8/peppy/services/connector/bridge/networks/fake"
)

// startFakeControl is a no-op in release builds. The control socket is compiled only with the
// peppy_fakecontrol tag, so PEPPY_CONNECTOR_FAKE_CONTROL has no effect here.
func startFakeControl(context.Context, *fake.Network) error {
	return nil
}
