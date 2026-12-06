package wire

// Host to plugin methods.
const (
	MInit        = "init"
	MStart       = "start"
	MLoginStart  = "login_start"
	MLoginInput  = "login_input"
	MLoginCancel = "login_cancel"
	MSend        = "send"
	MFetchMedia  = "fetch_media"
	MLogout      = "logout"
	MPause       = "pause"
	MResume      = "resume"
	MStop        = "stop"
	MStoreClose  = "store_close"
	MCancel      = "cancel"
)

// Plugin to host methods.
const (
	MSinkLoginStep       = "sink_login_step"
	MSinkAccountState    = "sink_account_state"
	MSinkEvent           = "sink_event"
	MMediaChunk          = "media_chunk"
	MStoreLeaseAccount   = "store_lease_account"
	MStoreLeasePending   = "store_lease_pending"
	MStorePromotePending = "store_promote_pending"
	MStoreDeleteAccount  = "store_delete_account"
	MStoreDeletePending  = "store_delete_pending"
)
