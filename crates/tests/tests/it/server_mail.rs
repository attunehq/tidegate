//! The SMTP mailer, over a real connection to a server of the test's own that records what it
//! is asked to do: whom a mail is addressed to is exactly the address stored.

use std::sync::{Arc, Mutex};

use tidegate_domain::config::{MailConfig, MailFrom, MailTls};
use tidegate_server::mail::{MailError, Mailer, Outgoing, Smtp};
use tidegate_store::outbox::Retry;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpListener, TcpStream};

/// The lines an SMTP server was sent, across every connection.
type Received = Arc<Mutex<Vec<String>>>;

/// Answers one SMTP client, taking every mail it is given and recording each line it is sent.
async fn answer(stream: TcpStream, received: Received) -> std::io::Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    writer.write_all(b"220 test\r\n").await?;
    let mut in_data = false;
    while let Some(line) = lines.next_line().await? {
        let reply: &[u8] = match line.as_str() {
            "." if in_data => {
                in_data = false;
                b"250 queued\r\n"
            }
            _ if in_data => b"",
            "DATA" => {
                in_data = true;
                b"354 go on\r\n"
            }
            _ => b"250 ok\r\n",
        };
        received.lock().unwrap().push(line);
        writer.write_all(reply).await?;
    }
    Ok(())
}

/// A mailer on an SMTP server of the test's own, and what that server is sent.
async fn mailer() -> (Mailer, Received) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let received = Received::default();
    let recording = Arc::clone(&received);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(answer(stream, Arc::clone(&recording)));
        }
    });
    let smtp = Smtp::new(&MailConfig {
        host: "127.0.0.1".to_owned(),
        port,
        tls: MailTls::None,
        credentials: None,
        from: MailFrom::parse("Tidegate <alerts@example.test>").unwrap(),
    })
    .unwrap();
    (Mailer::new(smtp), received)
}

async fn send(mailer: &Mailer, to: &str) -> Result<(), MailError> {
    mailer
        .send(Outgoing {
            to,
            subject: "Subject",
            body: "Body",
        })
        .await
}

/// The lines received that start with `prefix`.
fn starting(received: &Received, prefix: &str) -> Vec<String> {
    received
        .lock()
        .unwrap()
        .iter()
        .filter(|line| line.starts_with(prefix))
        .cloned()
        .collect()
}

#[tokio::test]
async fn mails_exactly_the_address_it_is_given_with_no_display_name() {
    let (mailer, received) = mailer().await;

    for to in [
        "ada@example.test",
        "ada+1@example.test",
        "o'hara.x_y@mail.example-host.test",
    ] {
        send(&mailer, to).await.unwrap();
    }

    assert_eq!(
        starting(&received, "RCPT TO:"),
        [
            "RCPT TO:<ada@example.test>",
            "RCPT TO:<ada+1@example.test>",
            "RCPT TO:<o'hara.x_y@mail.example-host.test>",
        ]
    );
    assert_eq!(
        starting(&received, "To: "),
        [
            "To: ada@example.test",
            "To: ada+1@example.test",
            "To: o'hara.x_y@mail.example-host.test",
        ]
    );
}

#[tokio::test]
async fn sends_nothing_to_a_recipient_that_is_not_a_bare_address() {
    let (mailer, received) = mailer().await;

    for to in [
        "a<ada@example.test>",
        "<ada@example.test>",
        "Ada <ada@example.test>",
        "ada@example.test, bea@example.test",
    ] {
        match send(&mailer, to).await {
            Err(error) => assert_eq!(error.retry, Retry::Never, "{to}: {error:?}"),
            Ok(()) => panic!("{to} was mailed: {:?}", starting(&received, "RCPT TO:")),
        }
    }

    assert_eq!(starting(&received, "RCPT TO:"), Vec::<String>::new());
}
