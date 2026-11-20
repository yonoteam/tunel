//! Compatibility at the patched dependency boundary; all keys are generated locally.
use std::io::{BufRead, BufReader, Write};
use std::time::{Duration, SystemTime};
use web_push::{
    IsahcWebPushClient, SubscriptionInfo, VapidSignatureBuilder, WebPushClient, WebPushError,
    WebPushMessageBuilder,
};

#[test]
fn existing_openssl_sec1_and_pkcs8_keys_keep_the_same_public_key() {
    let dir = tempfile::tempdir().unwrap();
    let sec1 = dir.path().join("sec1.pem");
    let pkcs8 = dir.path().join("pkcs8.pem");
    let generated = std::process::Command::new("openssl")
        .args([
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
        ])
        .arg(&sec1)
        .output()
        .unwrap();
    assert!(generated.status.success(), "{generated:?}");
    let converted = std::process::Command::new("openssl")
        .args(["pkcs8", "-topk8", "-nocrypt", "-in"])
        .arg(&sec1)
        .arg("-out")
        .arg(&pkcs8)
        .output()
        .unwrap();
    assert!(converted.status.success(), "{converted:?}");
    let public = std::process::Command::new("openssl")
        .args(["pkey", "-in"])
        .arg(&sec1)
        .args(["-pubout", "-outform", "DER"])
        .output()
        .unwrap();
    assert!(public.status.success(), "{public:?}");
    let expected = &public.stdout[public.stdout.len() - 65..];
    let subscription = SubscriptionInfo::new("https://web.push.apple.com/test", "", "");
    for key in [&sec1, &pkcs8] {
        let pem = std::fs::read(key).unwrap();
        let reusable = VapidSignatureBuilder::from_pem_no_sub(pem.as_slice()).unwrap();
        assert_eq!(reusable.get_public_key(), expected);
        let signature = VapidSignatureBuilder::from_pem(pem.as_slice(), &subscription)
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(signature.auth_k, expected);
    }
}

async fn response(status: u16, retry: Option<&str>) -> (Result<(), WebPushError>, String) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/push", listener.local_addr().unwrap());
    let headers = retry
        .map(|value| format!("Retry-After: {value}\r\n"))
        .unwrap_or_default();
    let peer = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut request = String::new();
        loop {
            let mut line = String::new();
            assert!(
                reader.read_line(&mut line).unwrap() > 0,
                "request ended before headers"
            );
            request.push_str(&line);
            if line == "\r\n" {
                break;
            }
        }
        write!(
            stream,
            "HTTP/1.1 {status} Test\r\n{headers}Content-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        request
    });
    let subscription = SubscriptionInfo::new(endpoint.as_str(), "", "");
    let mut builder = WebPushMessageBuilder::new(&subscription);
    builder.set_ttl(123);
    let client = IsahcWebPushClient::new().unwrap();
    let result = tokio::time::timeout(proto::testing::WAIT, client.send(builder.build().unwrap()))
        .await
        .expect("local push response");
    let request = peer.join().unwrap();
    assert!(
        request
            .lines()
            .any(|line| line.eq_ignore_ascii_case("ttl: 123")),
        "{request}"
    );
    (result, request)
}

#[tokio::test]
async fn retry_after_seconds_dates_and_invalid_values_preserve_error_semantics() {
    assert_eq!(
        response(503, Some("42")).await.0,
        Err(WebPushError::ServerError(Some(Duration::from_secs(42))))
    );
    assert_eq!(
        response(503, Some("Sun, 06 Nov 1994 08:49:37 GMT")).await.0,
        Err(WebPushError::ServerError(Some(Duration::ZERO)))
    );
    assert_eq!(
        response(503, Some("invalid date")).await.0,
        Err(WebPushError::ServerError(None))
    );
    let future = httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(3600));
    let Err(WebPushError::ServerError(Some(delay))) = response(503, Some(&future)).await.0 else {
        panic!("HTTP date retry was not preserved")
    };
    assert!(
        delay > Duration::from_secs(3590) && delay <= Duration::from_secs(3600),
        "{delay:?}"
    );
}

#[tokio::test]
async fn client_status_classes_remain_distinct() {
    for (status, expected) in [
        (401, WebPushError::Unauthorized),
        (404, WebPushError::EndpointNotFound),
        (410, WebPushError::EndpointNotValid),
        (413, WebPushError::PayloadTooLarge),
        (400, WebPushError::BadRequest(None)),
    ] {
        assert_eq!(response(status, None).await.0, Err(expected));
    }
    assert_eq!(response(201, None).await.0, Ok(()));
}
