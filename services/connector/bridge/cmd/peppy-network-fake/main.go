// Command peppy-network-fake runs the fake network as a bridge plugin program. It is the dev stack's
// fake plugin and the reference for the plugin SDK.
package main

import (
	"log"

	"github.com/mattv8/peppy/services/connector/bridge/networks/fake"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/sdk"
)

func main() {
	if err := sdk.Serve(fake.New()); err != nil {
		log.Fatal(err)
	}
}
