package server

import "testing"

func TestLogoutProviderCallbackIntervalIsAccountScoped(t *testing.T) {
	var work accountWork
	key := accountKey{network: "one", id: "account"}
	otherNetwork := accountKey{network: "two", id: "account"}
	otherAccount := accountKey{network: "one", id: "other"}
	for _, k := range []accountKey{key, otherNetwork, otherAccount} {
		work.beginLogout(k)
	}
	check := func(k accountKey, loggedOut, wantConsumed bool) {
		t.Helper()
		admitted, consumed := work.admitAccountState(k, loggedOut)
		if admitted || consumed != wantConsumed {
			t.Fatalf("key %v loggedOut %v: admitted=%v consumed=%v", k, loggedOut, admitted, consumed)
		}
	}
	check(key, true, false)
	work.setProviderCall(key, true)
	check(key, true, true)
	check(key, false, false)
	check(otherNetwork, true, false)
	check(otherAccount, true, false)
	work.setProviderCall(key, false)
	check(key, true, false)
	work.finishLogout(key, false)
	check(key, true, false)
}
