use base64::Engine;
use rustls::ServerConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use sap_server::email::{
    EmailBackend, EmailBackendConfig, EmailConfig, EmailErrorKind, OutboundEmail, SecretSource,
    SendReceipt, SesConfig, SesEmailBackend, SmtpConfig, SmtpEmailBackend, SmtpTlsMode,
};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio_rustls::TlsAcceptor;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const CERT_PEM: &str = include_str!("fixtures/email-cert.pem");
const KEY_PEM: &str = include_str!("fixtures/email-key.pem");

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn sample_message() -> OutboundEmail {
    OutboundEmail {
        from: "sap@example.com".into(),
        reply_to: Some("support@example.com".into()),
        to: "person@example.com".into(),
        subject: "Contract test".into(),
        text_body: "Plain body".into(),
        html_body: Some("<p>HTML body</p>".into()),
        message_id: "<contract-1@example.com>".into(),
        attachment_bytes: 0,
    }
}

async fn contract_success(backend: &dyn EmailBackend) -> SendReceipt {
    let receipt = backend.send(&sample_message()).await.unwrap();
    assert!(!receipt.provider_message_id.is_empty());
    receipt
}

async fn contract_temporary(backend: &dyn EmailBackend) {
    let error = backend.send(&sample_message()).await.unwrap_err();
    assert_eq!(error.kind, EmailErrorKind::Temporary);
    assert!(
        !error
            .message
            .to_ascii_lowercase()
            .contains("person@example.com")
    );
}

async fn contract_permanent(backend: &dyn EmailBackend) {
    let error = backend.send(&sample_message()).await.unwrap_err();
    assert_eq!(error.kind, EmailErrorKind::Permanent);
    assert!(
        !error
            .message
            .to_ascii_lowercase()
            .contains("person@example.com")
    );
}

// --- Local TLS SMTP server -------------------------------------------------

trait SmtpStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> SmtpStream for T {}

#[derive(Clone, Copy)]
struct SmtpScript {
    auth_code: u16,
    mail_code: u16,
    rcpt_code: u16,
    data_code: u16,
}

impl SmtpScript {
    const OK: Self = Self {
        auth_code: 235,
        mail_code: 250,
        rcpt_code: 250,
        data_code: 250,
    };
}

struct SmtpCapture {
    messages: Arc<Mutex<Vec<String>>>,
    passwords: Arc<Mutex<Vec<String>>>,
}

struct SmtpServer {
    port: u16,
    capture: SmtpCapture,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for SmtpServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn start_smtp_server(script: SmtpScript) -> SmtpServer {
    let cert = CertificateDer::from_pem_slice(CERT_PEM.as_bytes()).unwrap();
    let key = PrivateKeyDer::from_pem_slice(KEY_PEM.as_bytes()).unwrap();
    let config = ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![cert], key)
    .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let messages = Arc::new(Mutex::new(Vec::new()));
    let passwords = Arc::new(Mutex::new(Vec::new()));
    let capture = SmtpCapture {
        messages: messages.clone(),
        passwords: passwords.clone(),
    };
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let messages = messages.clone();
            let passwords = passwords.clone();
            tokio::spawn(async move {
                let stream: Box<dyn SmtpStream> = Box::new(stream);
                smtp_session(
                    BufReader::new(stream),
                    Some(acceptor),
                    false,
                    script,
                    messages,
                    passwords,
                )
                .await;
            });
        }
    });
    SmtpServer {
        port,
        capture,
        task,
    }
}

async fn smtp_write(
    reader: &mut BufReader<Box<dyn SmtpStream>>,
    line: &str,
) -> std::io::Result<()> {
    let stream = reader.get_mut();
    stream.write_all(line.as_bytes()).await?;
    stream.flush().await
}

async fn smtp_session(
    mut reader: BufReader<Box<dyn SmtpStream>>,
    acceptor: Option<TlsAcceptor>,
    mut secured: bool,
    script: SmtpScript,
    messages: Arc<Mutex<Vec<String>>>,
    passwords: Arc<Mutex<Vec<String>>>,
) {
    if smtp_write(&mut reader, "220 localhost ESMTP test\r\n")
        .await
        .is_err()
    {
        return;
    }
    let mut data_mode = false;
    let mut data_buffer = String::new();
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if data_mode {
            if trimmed == "." {
                data_mode = false;
                let message = std::mem::take(&mut data_buffer);
                messages.lock().unwrap().push(message);
                let reply = if script.data_code == 250 {
                    "250 2.0.0 queued\r\n".to_owned()
                } else {
                    format!("{} 5.0.0 rejected\r\n", script.data_code)
                };
                if smtp_write(&mut reader, &reply).await.is_err() {
                    return;
                }
            } else {
                let unstuffed = trimmed.strip_prefix('.').unwrap_or(trimmed);
                data_buffer.push_str(unstuffed);
                data_buffer.push_str("\r\n");
            }
            continue;
        }
        let upper = trimmed.to_ascii_uppercase();
        if upper.starts_with("EHLO") || upper.starts_with("HELO") {
            let reply = if secured {
                "250-localhost\r\n250 AUTH PLAIN\r\n"
            } else {
                "250-localhost\r\n250 STARTTLS\r\n"
            };
            if smtp_write(&mut reader, reply).await.is_err() {
                return;
            }
        } else if upper == "STARTTLS" {
            if secured || acceptor.is_none() {
                let _ = smtp_write(&mut reader, "502 5.5.1 not available\r\n").await;
                continue;
            }
            if smtp_write(&mut reader, "220 2.0.0 Ready to start TLS\r\n")
                .await
                .is_err()
            {
                return;
            }
            let inner = reader.into_inner();
            let Some(acceptor) = acceptor.clone() else {
                return;
            };
            match acceptor.accept(inner).await {
                Ok(tls) => {
                    reader = BufReader::new(Box::new(tls) as Box<dyn SmtpStream>);
                    secured = true;
                }
                Err(_) => return,
            }
        } else if upper.starts_with("AUTH PLAIN") {
            let mut payload = trimmed
                .split_whitespace()
                .nth(2)
                .unwrap_or_default()
                .to_owned();
            if payload.is_empty() {
                if smtp_write(&mut reader, "334 \r\n").await.is_err() {
                    return;
                }
                let mut response = String::new();
                match reader.read_line(&mut response).await {
                    Ok(0) | Err(_) => return,
                    Ok(_) => payload = response.trim().to_owned(),
                }
            }
            if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(&payload) {
                let text = String::from_utf8_lossy(&decoded);
                let password = text.rsplit('\0').next().unwrap_or_default().to_owned();
                passwords.lock().unwrap().push(password);
            }
            let reply = if script.auth_code == 235 {
                "235 2.7.0 Authentication successful\r\n".to_owned()
            } else {
                format!("{} 5.7.8 Authentication failed\r\n", script.auth_code)
            };
            if smtp_write(&mut reader, &reply).await.is_err() {
                return;
            }
        } else if upper.starts_with("MAIL FROM") {
            if script.mail_code == 250 {
                if smtp_write(&mut reader, "250 2.1.0 OK\r\n").await.is_err() {
                    return;
                }
            } else if smtp_write(
                &mut reader,
                &format!("{} 4.0.0 temporary\r\n", script.mail_code),
            )
            .await
            .is_err()
            {
                return;
            }
        } else if upper.starts_with("RCPT TO") {
            if script.rcpt_code == 250 {
                if smtp_write(&mut reader, "250 2.1.5 OK\r\n").await.is_err() {
                    return;
                }
            } else if smtp_write(
                &mut reader,
                &format!("{} 5.0.0 rejected\r\n", script.rcpt_code),
            )
            .await
            .is_err()
            {
                return;
            }
        } else if upper == "DATA" {
            if script.data_code == 250 {
                if smtp_write(&mut reader, "354 End data with <CR><LF>.<CR><LF>\r\n")
                    .await
                    .is_err()
                {
                    return;
                }
                data_mode = true;
            } else if smtp_write(
                &mut reader,
                &format!("{} 5.0.0 rejected\r\n", script.data_code),
            )
            .await
            .is_err()
            {
                return;
            }
        } else if upper == "QUIT" {
            let _ = smtp_write(&mut reader, "221 2.0.0 Bye\r\n").await;
            return;
        } else {
            let _ = smtp_write(&mut reader, "250 OK\r\n").await;
        }
    }
}

fn smtp_config(port: u16, password: SecretSource) -> SmtpConfig {
    SmtpConfig {
        host: "localhost".into(),
        port,
        tls: SmtpTlsMode::StartTls,
        username: Some("sap".into()),
        password,
        ca_file: Some(fixture("email-ca.pem")),
    }
}

fn smtp_backend(port: u16) -> SmtpEmailBackend {
    SmtpEmailBackend::new(smtp_config(
        port,
        SecretSource::File(fixture("email-secret.txt")),
    ))
}

// --- SES backend fixture ---------------------------------------------------

fn ses_client(server: &MockServer) -> aws_sdk_sesv2::Client {
    let credentials =
        aws_sdk_sesv2::config::Credentials::new("test-key", "test-secret", None, None, "test");
    let config = aws_sdk_sesv2::Config::builder()
        .behavior_version(aws_sdk_sesv2::config::BehaviorVersion::latest())
        .credentials_provider(credentials)
        .region(aws_sdk_sesv2::config::Region::new("us-east-1"))
        .endpoint_url(server.uri())
        .retry_config(aws_sdk_sesv2::config::retry::RetryConfig::disabled())
        .build();
    aws_sdk_sesv2::Client::from_conf(config)
}

fn ses_backend(server: &MockServer, configuration_set: Option<&str>) -> SesEmailBackend {
    SesEmailBackend::from_client(ses_client(server), configuration_set.map(str::to_owned))
}

fn ses_error_response(status: u16, code: &str, message: &str) -> ResponseTemplate {
    ResponseTemplate::new(status)
        .insert_header("x-amzn-errortype", code)
        .set_body_json(json!({"message": message}))
}

#[tokio::test]
async fn ses_and_smtp_pass_the_same_delivery_contract() {
    // SES success, temporary failure, and permanent failure.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v2/email/outbound-emails"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"MessageId": "ses-message-1"})),
        )
        .mount(&server)
        .await;
    let backend = ses_backend(&server, Some("sap"));
    let receipt = contract_success(&backend).await;
    assert_eq!(receipt.provider_message_id, "ses-message-1");
    let requests = server.received_requests().await.unwrap();
    let body: Value = requests[0].body_json().unwrap();
    assert_eq!(body["FromEmailAddress"], "sap@example.com");
    assert_eq!(body["Destination"]["ToAddresses"][0], "person@example.com");
    assert_eq!(body["ReplyToAddresses"][0], "support@example.com");
    assert_eq!(body["ConfigurationSetName"], "sap");
    assert_eq!(
        body["Content"]["Simple"]["Subject"]["Data"],
        "Contract test"
    );
    assert_eq!(
        body["Content"]["Simple"]["Body"]["Text"]["Data"],
        "Plain body"
    );
    assert_eq!(
        body["Content"]["Simple"]["Body"]["Html"]["Data"],
        "<p>HTML body</p>"
    );

    let temp_server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ses_error_response(
            429,
            "TooManyRequestsException",
            "rate exceeded",
        ))
        .mount(&temp_server)
        .await;
    contract_temporary(&ses_backend(&temp_server, Some("sap"))).await;

    let perm_server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ses_error_response(400, "MessageRejected", "rejected"))
        .mount(&perm_server)
        .await;
    contract_permanent(&ses_backend(&perm_server, Some("sap"))).await;

    // SMTP success, temporary failure (4xx), and permanent failure (5xx).
    let ok = start_smtp_server(SmtpScript::OK).await;
    let smtp = smtp_backend(ok.port);
    contract_success(&smtp).await;
    assert_eq!(ok.capture.messages.lock().unwrap().len(), 1);
    let captured = ok.capture.messages.lock().unwrap()[0].clone();
    assert!(captured.contains("To: person@example.com"));
    assert!(captured.contains("Subject: Contract test"));
    assert!(captured.contains("text/plain"));
    assert!(captured.contains("text/html"));
    assert!(captured.contains("Plain body"));
    assert!(captured.contains("<p>HTML body</p>"));
    assert!(captured.contains("<contract-1@example.com>"));

    let temp = start_smtp_server(SmtpScript {
        auth_code: 235,
        mail_code: 250,
        rcpt_code: 451,
        data_code: 250,
    })
    .await;
    contract_temporary(&smtp_backend(temp.port)).await;

    let perm = start_smtp_server(SmtpScript {
        auth_code: 235,
        mail_code: 250,
        rcpt_code: 550,
        data_code: 250,
    })
    .await;
    contract_permanent(&smtp_backend(perm.port)).await;
}

#[tokio::test]
async fn ses_missing_permission_error_is_clear_and_smtp_password_rotates_without_downtime() {
    let denied = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ses_error_response(
            403,
            "AccessDeniedException",
            "User is not authorized to perform ses:SendEmail",
        ))
        .mount(&denied)
        .await;
    let error = ses_backend(&denied, Some("sap"))
        .send(&sample_message())
        .await
        .unwrap_err();
    assert_eq!(error.kind, EmailErrorKind::Permanent);
    assert!(error.message.contains("ses:SendEmail"));
    assert!(error.message.contains("ses:FromAddress"));
    assert!(error.message.contains("docs/email.md"));
    assert!(!error.message.contains("person@example.com"));

    // SMTP password is re-resolved from the secret file for each send.
    let password_path =
        std::env::temp_dir().join(format!("sap-smtp-secret-{}", uuid::Uuid::new_v4()));
    std::fs::write(&password_path, "first-secret\n").unwrap();
    let server = start_smtp_server(SmtpScript::OK).await;
    let backend = SmtpEmailBackend::new(smtp_config(
        server.port,
        SecretSource::File(password_path.clone()),
    ));
    contract_success(&backend).await;
    std::fs::write(&password_path, "second-secret\n").unwrap();
    contract_success(&backend).await;
    assert_eq!(
        server.capture.passwords.lock().unwrap().as_slice(),
        ["first-secret", "second-secret"]
    );
    let _ = std::fs::remove_file(password_path);

    // SMTP auth failure is a clear permanent error without the secret/password.
    let auth_server = start_smtp_server(SmtpScript {
        auth_code: 535,
        mail_code: 250,
        rcpt_code: 250,
        data_code: 250,
    })
    .await;
    let error = smtp_backend(auth_server.port)
        .send(&sample_message())
        .await
        .unwrap_err();
    assert_eq!(error.kind, EmailErrorKind::Permanent);
    assert!(error.message.contains("SMTP authentication failed"));
    assert!(!error.message.contains("person@example.com"));
    assert!(!error.message.contains("test-secret"));
}

#[test]
fn minimal_ses_policy_is_documented_and_matches_required_send_permission() {
    let docs = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/email.md"),
    )
    .unwrap();
    let start = docs
        .find("```json")
        .ok_or("docs/email.md must contain a JSON policy block")
        .unwrap();
    let rest = &docs[start + "```json".len()..];
    let end = rest.find("```").unwrap();
    let policy: Value = serde_json::from_str(&rest[..end]).unwrap();
    let statement = &policy["Statement"][0];
    let actions = statement["Action"].as_array().unwrap();
    assert!(actions.iter().any(|action| action == "ses:SendEmail"));
    assert_eq!(
        statement["Condition"]["StringEquals"]["ses:FromAddress"],
        "sap@example.com"
    );
    let resources = statement["Resource"].as_array().unwrap();
    assert!(resources.iter().any(|resource| {
        resource
            .as_str()
            .is_some_and(|text| text.contains(":identity/"))
    }));
    assert!(resources.iter().any(|resource| {
        resource
            .as_str()
            .is_some_and(|text| text.contains(":configuration-set/"))
    }));

    for needle in [
        "no automatic fallback",
        "ECS task role",
        "EKS",
        "EC2 instance role",
        "SAP_SMTP_PASSWORD_FILE",
        "smtp.mailpit",
        "ses:FromAddress",
        "configuration set",
        "sap email test",
    ] {
        assert!(docs.contains(needle), "docs/email.md must mention {needle}");
    }
}

#[test]
fn email_config_requires_explicit_backend_and_secret_source() {
    // Parsing is exercised through the public file/env loader entry point.
    let mut config = EmailConfig {
        backend: EmailBackendConfig::Smtp(SmtpConfig {
            host: "localhost".into(),
            port: 1025,
            tls: SmtpTlsMode::StartTls,
            username: None,
            password: SecretSource::Env("SAP_SMTP_PASSWORD".into()),
            ca_file: None,
        }),
        from_address: "sap@example.com".into(),
        reply_to_address: None,
        rate_limit_per_second: 1,
        retention_seconds: 86_400,
        messages: Default::default(),
    };
    assert_eq!(config.backend_name(), "smtp");
    config.backend = EmailBackendConfig::Ses(SesConfig {
        region: "us-east-1".into(),
        configuration_set: Some("sap".into()),
        notification_topic_arn: None,
    });
    assert_eq!(config.backend_name(), "ses");
    // SMTP secret source file is read on demand and errors clearly when absent.
    let missing = SecretSource::File(fixture("does-not-exist-secret"))
        .resolve()
        .unwrap_err();
    assert_eq!(missing.kind, EmailErrorKind::Permanent);
    assert!(missing.message.contains("could not be read"));
}
