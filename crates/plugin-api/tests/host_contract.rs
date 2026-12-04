use peppy_plugin_api::{
    CallContext, HostDispatcher, HostError, HostErrorCode, SurfaceKind, SurfaceRef,
};
use serde_json::{Value, json};

struct Dispatcher;

impl HostDispatcher for Dispatcher {
    fn call(&self, ctx: &CallContext, method: &str, _: Value) -> Result<Value, HostError> {
        if method == "context.current" {
            Ok(json!({"surface": ctx.surface}))
        } else {
            Err(HostError {
                code: HostErrorCode::Unavailable,
                message: "unavailable".into(),
            })
        }
    }
}

#[test]
fn host_surface_and_error_have_contract_wire_names() {
    let ctx = CallContext {
        plugin_id: "com.example.plugin".into(),
        instance: 1,
        generation: 2,
        surface: Some(SurfaceRef {
            kind: SurfaceKind::ConversationTab,
            id: "notes".into(),
        }),
        conversation_id: None,
        message_id: None,
    };
    assert_eq!(
        Dispatcher.call(&ctx, "context.current", json!({})).unwrap(),
        json!({"surface": {"kind": "conversationTab", "id": "notes"}})
    );
    let error = Dispatcher.call(&ctx, "unknown", json!({})).unwrap_err();
    assert_eq!(
        serde_json::to_value(error).unwrap(),
        json!({"code": "unavailable", "message": "unavailable"})
    );
    assert!(
        serde_json::from_value::<SurfaceRef>(json!({"kind":"view","id":"x","extra":true})).is_err()
    );
}
