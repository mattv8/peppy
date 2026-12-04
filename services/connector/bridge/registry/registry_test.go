package registry

import (
	"testing"

	"github.com/mattv8/peppy/services/connector/bridge/network"
)

// stub satisfies network.Network through its embedded nil interface. Only Descriptor is used.
type stub struct {
	network.Network
	id string
}

func (s stub) Descriptor() network.NetworkDescriptor {
	return network.NetworkDescriptor{ID: s.id}
}

func reset(t *testing.T) {
	t.Helper()
	mu.Lock()
	clear(networks)
	mu.Unlock()
	t.Cleanup(func() {
		mu.Lock()
		clear(networks)
		mu.Unlock()
	})
}

func TestRegisterGetAndAllSorted(t *testing.T) {
	reset(t)
	Register(stub{id: "whatsapp"})
	Register(stub{id: "fake"})

	got, ok := Get("fake")
	if !ok || got.Descriptor().ID != "fake" {
		t.Fatalf("Get(fake) = %v, %v", got, ok)
	}
	if _, ok := Get("missing"); ok {
		t.Fatal("Get(missing) found a network")
	}
	all := All()
	if len(all) != 2 || all[0].Descriptor().ID != "fake" || all[1].Descriptor().ID != "whatsapp" {
		t.Fatalf("All() not sorted by id: %v", all)
	}
}

func TestRegisterDuplicatePanics(t *testing.T) {
	reset(t)
	Register(stub{id: "fake"})
	defer func() {
		if recover() == nil {
			t.Fatal("duplicate Register did not panic")
		}
		if len(All()) != 1 {
			t.Fatal("duplicate Register replaced the first network")
		}
	}()
	Register(stub{id: "fake"})
}

func TestRegisterRejectsNilAndEmptyID(t *testing.T) {
	reset(t)
	mustPanic(t, "nil", func() { Register(nil) })
	mustPanic(t, "empty id", func() { Register(stub{id: ""}) })
}

func mustPanic(t *testing.T, name string, fn func()) {
	t.Helper()
	defer func() {
		if recover() == nil {
			t.Fatalf("%s did not panic", name)
		}
	}()
	fn()
}
