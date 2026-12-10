use super::parse_conversation_folder;
use peppy_client_core::ConversationFolder;

#[test]
fn conversation_folder_accepts_only_contract_values() {
    assert_eq!(
        parse_conversation_folder("inbox").unwrap(),
        ConversationFolder::Inbox
    );
    assert_eq!(
        parse_conversation_folder("archived").unwrap(),
        ConversationFolder::Archived
    );
    assert_eq!(
        parse_conversation_folder("spam").unwrap(),
        ConversationFolder::Spam
    );
    for rejected in ["Inbox", "deleted", ""] {
        assert!(parse_conversation_folder(rejected).is_err(), "{rejected:?}");
    }
}
