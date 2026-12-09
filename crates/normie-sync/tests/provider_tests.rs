use normie_core::domain::MailboxRole;
use normie_sync::provider::{FakeMailProvider, MailProvider};

#[test]
fn provider_capabilities_match_gmail_and_icloud_models() {
    let gmail = FakeMailProvider::gmail("me@example.com");
    let gmail_ref: &dyn MailProvider = &gmail;
    assert!(gmail_ref.caps().condstore);
    assert!(!gmail_ref.caps().qresync);
    assert!(gmail_ref.caps().labels);
    assert!(gmail_ref.caps().server_threads);
    assert!(gmail_ref.caps().saves_sent);
    assert!(
        gmail_ref
            .list_mailboxes()
            .unwrap()
            .iter()
            .any(|m| m.role == Some(MailboxRole::All))
    );

    let icloud = FakeMailProvider::icloud("me@icloud.com");
    let icloud_ref: &dyn MailProvider = &icloud;
    assert!(icloud_ref.caps().condstore);
    assert!(icloud_ref.caps().qresync);
    assert!(!icloud_ref.caps().move_cap);
    assert!(!icloud_ref.caps().labels);
    assert!(!icloud_ref.caps().server_threads);
    assert!(!icloud_ref.caps().saves_sent);
    assert!(
        icloud_ref
            .list_mailboxes()
            .unwrap()
            .iter()
            .any(|m| m.role == Some(MailboxRole::Archive))
    );
}
