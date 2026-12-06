// Command v11plugin is the fake network packaged as version 1.1.0 for the update tests. Its
// descriptor names the version, so a worker session shows which package is running.
package main

import (
	"log"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/networks/fake"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/sdk"
)

// named is the fake network with a descriptor that names version 1.1.0.
type named struct{ network.Network }

func (n named) Descriptor() network.NetworkDescriptor {
	d := n.Network.Descriptor()
	out, err := network.NewNetworkDescriptor(d.ID, "Fake network 1.1.0", d.LoginFlows, d.SendSupported)
	if err != nil {
		log.Fatal(err)
	}
	return out
}

func main() {
	if err := sdk.Serve(named{fake.New()}); err != nil {
		log.Fatal(err)
	}
}
