use async_imap::Client;
use futures_util::TryStreamExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn vendored_fetch_exposes_gmail_thr_id() {
    let (client_io, mut server_io) = tokio::io::duplex(4096);
    tokio::spawn(async move {
        server_io.write_all(b"* OK Ready\r\n").await.unwrap();
        let mut buf = [0u8; 512];
        let _ = server_io.read(&mut buf).await.unwrap();
        server_io
            .write_all(b"A0001 OK Logged in\r\n")
            .await
            .unwrap();
        let _ = server_io.read(&mut buf).await.unwrap();
        server_io
            .write_all(
                b"* 1 FETCH (UID 42 FLAGS (\\Seen) X-GM-THRID 1278455344230334865 X-GM-MSGID 999 X-GM-LABELS (\\Inbox))\r\nA0002 OK Success\r\n",
            )
            .await
            .unwrap();
    });

    let mut client = Client::new(client_io);
    let _ = client.read_response().await.unwrap();
    let mut session = client.login("u", "p").await.unwrap();
    let stream = session
        .uid_fetch("42", "(UID FLAGS X-GM-THRID X-GM-MSGID X-GM-LABELS)")
        .await
        .unwrap();
    let fetches: Vec<_> = stream.try_collect().await.unwrap();
    assert_eq!(fetches.len(), 1);
    assert_eq!(fetches[0].uid, Some(42));
    assert_eq!(fetches[0].gmail_thr_id(), Some(1278455344230334865));
    assert_eq!(fetches[0].gmail_msg_id(), Some(&999));
}

#[tokio::test]
async fn vendored_append_exposes_appenduid() {
    let (client_io, mut server_io) = tokio::io::duplex(4096);
    tokio::spawn(async move {
        server_io.write_all(b"* OK Ready\r\n").await.unwrap();
        let mut buf = [0u8; 512];
        let _ = server_io.read(&mut buf).await.unwrap();
        server_io
            .write_all(b"A0001 OK Logged in\r\n")
            .await
            .unwrap();
        let _ = server_io.read(&mut buf).await.unwrap();
        server_io
            .write_all(b"+ Ready for literal data\r\n")
            .await
            .unwrap();
        let _ = server_io.read(&mut buf).await.unwrap();
        server_io
            .write_all(b"A0002 OK [APPENDUID 38505 123] APPEND completed\r\n")
            .await
            .unwrap();
    });

    let mut client = Client::new(client_io);
    let _ = client.read_response().await.unwrap();
    let mut session = client.login("u", "p").await.unwrap();
    let append_uid = session
        .append(
            "Drafts",
            Some("(\\Draft)"),
            None,
            b"Subject: hi\r\n\r\nbody",
        )
        .await
        .unwrap()
        .expect("expected APPENDUID response code");
    assert_eq!(append_uid.uid_validity, 38505);
    assert_eq!(append_uid.first_uid(), Some(123));
}

#[tokio::test]
async fn vendored_uid_mv_and_uid_copy_expose_copyuid() {
    let (client_io, mut server_io) = tokio::io::duplex(4096);
    tokio::spawn(async move {
        server_io.write_all(b"* OK Ready\r\n").await.unwrap();
        let mut buf = [0u8; 512];
        let _ = server_io.read(&mut buf).await.unwrap();
        server_io
            .write_all(b"A0001 OK Logged in\r\n")
            .await
            .unwrap();
        let _ = server_io.read(&mut buf).await.unwrap();
        server_io
            .write_all(
                b"* OK [COPYUID 777 10:11 201:202]\r\n* 1 EXPUNGE\r\n* 1 EXPUNGE\r\nA0002 OK Done\r\n",
            )
            .await
            .unwrap();
        let _ = server_io.read(&mut buf).await.unwrap();
        server_io
            .write_all(b"A0003 OK [COPYUID 888 5 99] COPY completed\r\n")
            .await
            .unwrap();
    });

    let mut client = Client::new(client_io);
    let _ = client.read_response().await.unwrap();
    let mut session = client.login("u", "p").await.unwrap();

    let moved = session
        .uid_mv("10:11", "Archive")
        .await
        .unwrap()
        .expect("expected COPYUID from UID MOVE");
    assert_eq!(moved.uid_validity, 777);
    assert_eq!(moved.dest_uid_list(), vec![201, 202]);
    assert_eq!(moved.uid_map(), vec![(10, 201), (11, 202)]);

    let copied = session
        .uid_copy("5", "Archive")
        .await
        .unwrap()
        .expect("expected COPYUID from UID COPY");
    assert_eq!(copied.uid_validity, 888);
    assert_eq!(copied.dest_uid_list(), vec![99]);
}

#[tokio::test]
async fn vendored_session_enable_qresync() {
    let (client_io, mut server_io) = tokio::io::duplex(4096);
    tokio::spawn(async move {
        server_io.write_all(b"* OK Ready\r\n").await.unwrap();
        let mut buf = [0u8; 512];
        let _ = server_io.read(&mut buf).await.unwrap();
        server_io
            .write_all(b"A0001 OK Logged in\r\n")
            .await
            .unwrap();
        let n = server_io.read(&mut buf).await.unwrap();
        let cmd = std::str::from_utf8(&buf[..n]).unwrap();
        assert!(cmd.contains("ENABLE QRESYNC"), "unexpected cmd: {cmd}");
        server_io
            .write_all(b"* ENABLED QRESYNC CONDSTORE\r\nA0002 OK ENABLE completed\r\n")
            .await
            .unwrap();
    });

    let mut client = Client::new(client_io);
    let _ = client.read_response().await.unwrap();
    let mut session = client.login("u", "p").await.unwrap();
    let enabled = session.enable("QRESYNC").await.unwrap();
    assert!(enabled.has_str("QRESYNC"));
    assert!(enabled.has_str("qresync"));
}

#[tokio::test]
async fn vendored_fetch_gmail_quoted_labels_and_decode_gmail_label() {
    let (client_io, mut server_io) = tokio::io::duplex(4096);
    tokio::spawn(async move {
        server_io.write_all(b"* OK Ready\r\n").await.unwrap();
        let mut buf = [0u8; 512];
        let _ = server_io.read(&mut buf).await.unwrap();
        server_io
            .write_all(b"A0001 OK Logged in\r\n")
            .await
            .unwrap();
        let _ = server_io.read(&mut buf).await.unwrap();
        server_io
            .write_all(
                b"* 1 FETCH (UID 42 FLAGS (\\Seen) X-GM-THRID 1278455344230334865 X-GM-MSGID 999 X-GM-LABELS (\"\\\\Inbox\" \"\\\\Important\" \"Ads &- newsletters\"))\r\nA0002 OK Success\r\n",
            )
            .await
            .unwrap();
    });

    let mut client = Client::new(client_io);
    let _ = client.read_response().await.unwrap();
    let mut session = client.login("u", "p").await.unwrap();
    let stream = session
        .uid_fetch("42", "(UID FLAGS X-GM-THRID X-GM-MSGID X-GM-LABELS)")
        .await
        .unwrap();
    let fetches: Vec<_> = stream.try_collect().await.unwrap();
    assert_eq!(fetches.len(), 1);
    let raw_labels: Vec<String> = fetches[0]
        .gmail_labels()
        .unwrap()
        .iter()
        .map(|l| l.to_string())
        .collect();
    assert_eq!(
        raw_labels,
        vec![r"\\Inbox", r"\\Important", "Ads &- newsletters"]
    );
    let decoded: Vec<String> = raw_labels
        .iter()
        .map(|l| normie_core::domain::decode_gmail_label(l))
        .collect();
    assert_eq!(decoded, vec![r"\Inbox", r"\Important", "Ads & newsletters"]);
}

#[tokio::test]
async fn vendored_is_quoted_slice_distinguishes_quoted_strings_from_literals() {
    let (client_io, mut server_io) = tokio::io::duplex(4096);
    tokio::spawn(async move {
        server_io.write_all(b"* OK Ready\r\n").await.unwrap();
        let mut buf = [0u8; 512];
        let _ = server_io.read(&mut buf).await.unwrap();
        server_io
            .write_all(b"A0001 OK Logged in\r\n")
            .await
            .unwrap();
        let _ = server_io.read(&mut buf).await.unwrap();
        server_io
            .write_all(
                b"* LIST (\\HasNoChildren) \"/\" \"Quoted \\\"Box\\\"\"\r\n\
                  * LIST (\\HasNoChildren) \"/\" INBOX\r\n\
                  A0002 OK LIST completed\r\n",
            )
            .await
            .unwrap();
        let _ = server_io.read(&mut buf).await.unwrap();
        server_io
            .write_all(
                b"* 1 FETCH (UID 10 ENVELOPE (\"Tue, 08 Dec 2026 12:00:00 +0000\" \"Re: \\\"Hello\\\"\" ((\"Ada \\\"Lady\\\"\" NIL \"ada\" \"example.com\")) NIL NIL NIL NIL NIL NIL \"<m1@example.com>\"))\r\n\
                  * 2 FETCH (UID 11 ENVELOPE (\"Tue, 08 Dec 2026 12:00:00 +0000\" {13}\r\nRe: \\\"Hello\\\" NIL NIL NIL NIL NIL NIL NIL \"<m2@example.com>\"))\r\n\
                  A0003 OK FETCH completed\r\n",
            )
            .await
            .unwrap();
    });

    let mut client = Client::new(client_io);
    let _ = client.read_response().await.unwrap();
    let mut session = client.login("u", "p").await.unwrap();

    let names: Vec<_> = session
        .list(Some(""), Some("*"))
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(names.len(), 2);
    assert!(names[0].is_quoted_name());
    assert!(!names[1].is_quoted_name());

    let fetches: Vec<_> = session
        .uid_fetch("10:11", "(UID ENVELOPE)")
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(fetches.len(), 2);

    let env0 = fetches[0].envelope().unwrap();
    let subj0 = env0.subject.as_deref().unwrap();
    assert!(fetches[0].is_quoted_slice(subj0));
    let from0_name = env0.from.as_ref().unwrap()[0].name.as_deref().unwrap();
    assert!(fetches[0].is_quoted_slice(from0_name));

    let env1 = fetches[1].envelope().unwrap();
    let subj1 = env1.subject.as_deref().unwrap();
    assert!(!fetches[1].is_quoted_slice(subj1));
}
