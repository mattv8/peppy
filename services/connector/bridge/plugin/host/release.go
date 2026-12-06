// Package host runs network plugins inside the bridge. It verifies their packages, launches one
// fenced process per plugin and worker session, routes their account stores, and applies signed
// updates at session boundaries.
package host

import (
	"errors"

	"github.com/mattv8/peppy/services/connector/bridge/plugin/pkg"
)

// ErrPluginFailed marks a failure caused by the plugin itself: a handshake it refused or let time
// out, a descriptor for another network, or a session start it failed. Updates mark such a version
// bad; local failures such as a full disk or a failed fork do not wrap it.
var ErrPluginFailed = errors.New("plugin failed")

// Release is one verified plugin package version, ready to launch. Every launch verifies Archive
// against Pin again before anything reads it.
type Release struct {
	PluginID string
	Version  string
	Network  string
	Archive  string
	Pin      pkg.Pin
}
