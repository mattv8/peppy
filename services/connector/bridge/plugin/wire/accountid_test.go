package wire

import (
	"strings"
	"testing"

	"github.com/mattv8/peppy/services/connector/bridge/internal/validate"
)

// TestAccountIDDTOsRejectOverByteCap checks every plugin-wire DTO that carries an account id
// rejects an id that is under the rune cap but over the store byte cap (the rune-vs-byte
// mismatch window), and accepts an id at exactly the byte cap.
func TestAccountIDDTOsRejectOverByteCap(t *testing.T) {
	over := strings.Repeat("🦄", validate.AccountIDMaxBytes/4+1) // 65 runes, 260 bytes
	at := strings.Repeat("🦄", validate.AccountIDMaxBytes/4)     // 64 runes, 256 bytes

	overCases := []interface{ Validate() error }{
		LogoutRequest{AccountID: over},
		StoreCloseRequest{Kind: StoreKindAccount, Network: "whatsapp", ID: over},
		LeaseAccountRequest{Network: "whatsapp", AccountID: over},
		PromotePendingRequest{Network: "whatsapp", LoginID: testUUID, AccountID: over},
		DeleteAccountRequest{Network: "whatsapp", AccountID: over},
	}
	for _, v := range overCases {
		if err := v.Validate(); err == nil {
			t.Errorf("%T accepted an over-byte-cap account id", v)
		}
	}

	atCases := []interface{ Validate() error }{
		LogoutRequest{AccountID: at},
		StoreCloseRequest{Kind: StoreKindAccount, Network: "whatsapp", ID: at},
		LeaseAccountRequest{Network: "whatsapp", AccountID: at},
		PromotePendingRequest{Network: "whatsapp", LoginID: testUUID, AccountID: at},
		DeleteAccountRequest{Network: "whatsapp", AccountID: at},
	}
	for _, v := range atCases {
		if err := v.Validate(); err != nil {
			t.Errorf("%T rejected an at-byte-cap account id: %v", v, err)
		}
	}
}
