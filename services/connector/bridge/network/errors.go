package network

import "errors"

var (
	ErrAccountFenced     = errors.New("account is fenced")
	ErrUnknownLogin      = errors.New("unknown login")
	ErrMediaTooLarge     = errors.New("media exceeds the requested size")
	ErrHeldByPlugin      = errors.New("account database is held by plugin")
	ErrPluginUnavailable = errors.New("plugin unavailable")
	ErrSessionClosed     = errors.New("session closed")
	// ErrCloseUnconfirmed reports that a plugin process that may hold a database did not confirm
	// its exit within DatabaseCloseBudget. Nothing was deleted or moved; the caller may retry.
	ErrCloseUnconfirmed = errors.New("plugin exit not confirmed")
)
