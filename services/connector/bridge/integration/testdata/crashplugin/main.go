// Command crashplugin is the version 1.1.0 fake that exits the process in Start. The rollback
// tests package it as fake-v1.1.0: a session start on it kills the plugin, the way a broken
// release would.
package main

import (
	"context"
	"log"
	"os"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/networks/fake"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/sdk"
)

// crashing is the fake network with a version 1.1.0 descriptor whose Start exits.
type crashing struct{ network.Network }

func (c crashing) Descriptor() network.NetworkDescriptor {
	d := c.Network.Descriptor()
	out, err := network.NewNetworkDescriptor(d.ID, "Fake network 1.1.0", d.LoginFlows, d.SendSupported)
	if err != nil {
		log.Fatal(err)
	}
	return out
}

// Start exits the process without replying, so the start call fails.
func (crashing) Start(context.Context, network.EventSink, network.AccountStore) error {
	os.Exit(3)
	return nil
}

func main() {
	if err := sdk.Serve(crashing{fake.New()}); err != nil {
		log.Fatal(err)
	}
}
