//! Checks that a request really came from Alexa, as Amazon requires of a
//! custom skill hosted as a web service:
//!
//! 1. `SignatureCertChainUrl` must be `https://s3.amazonaws.com/echo.api/...`
//!    (port 443 if one is given), checked before anything is downloaded.
//! 2. The chain it names must lead to a trusted root, be valid now, and its
//!    first certificate must be issued to `echo-api.amazon.com`.
//! 3. `Signature-256` must be that certificate's SHA-256 RSA signature of the
//!    exact request body.
//!
//! The timestamp (150 s) and the skill id are checked in mod.rs, on the
//! parsed body. Chains are cached by URL for a day so most requests cost no
//! download. The cache holds at most a few entries.

use std::{
    collections::HashMap,
    io::Read,
    sync::Mutex,
    time::{Duration, Instant},
};

use base64::Engine;
use rustls_pki_types::{pem::PemObject, CertificateDer, ServerName, TrustAnchor, UnixTime};
use webpki::{ring as algs, EndEntityCert, KeyUsage};

/// The name Amazon's signing certificate must carry.
const SIGNER_NAME: &str = "echo-api.amazon.com";
/// The largest chain download accepted.
const MAX_CHAIN_BYTES: u64 = 64 * 1024;
/// How long a downloaded chain is reused before it is fetched again.
const CACHE_FOR: Duration = Duration::from_secs(24 * 3600);
/// How many chains the cache keeps. Amazon uses one at a time.
const CACHE_MAX: usize = 4;

/// Signatures on chain certificates that webpki may accept.
static CHAIN_ALGS: &[&dyn rustls_pki_types::SignatureVerificationAlgorithm] = &[
    algs::RSA_PKCS1_2048_8192_SHA256,
    algs::RSA_PKCS1_2048_8192_SHA384,
    algs::RSA_PKCS1_2048_8192_SHA512,
    algs::RSA_PKCS1_3072_8192_SHA384,
    algs::ECDSA_P256_SHA256,
    algs::ECDSA_P256_SHA384,
    algs::ECDSA_P384_SHA256,
    algs::ECDSA_P384_SHA384,
];

/// Why a request was refused. Logged, never sent back: Alexa only sees a 400.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    MissingHeaders,
    BadCertUrl,
    Download(String),
    BadChain(String),
    BadSignature,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::MissingHeaders => write!(f, "no Signature-256 or SignatureCertChainUrl header"),
            Refused::BadCertUrl => write!(f, "the certificate URL is not Amazon's"),
            Refused::Download(e) => write!(f, "could not download the certificate chain: {e}"),
            Refused::BadChain(e) => write!(f, "the certificate chain is not valid: {e}"),
            Refused::BadSignature => write!(f, "the signature does not match the body"),
        }
    }
}

/// Whether `url` is a place Amazon keeps its signing chains. Parsing removes
/// `.` and `..` segments and lowercases the scheme and host first, as Amazon
/// asks; the path prefix is compared case-sensitively.
pub fn cert_url_ok(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url.trim()) else { return false };
    u.scheme() == "https"
        && u.host_str() == Some("s3.amazonaws.com")
        && u.port().is_none_or(|p| p == 443)
        && u.path().starts_with("/echo.api/")
        && u.username().is_empty()
        && u.password().is_none()
}

pub struct Verifier {
    anchors: Vec<TrustAnchor<'static>>,
    /// URL -> (when fetched, DER certificates).
    cache: Mutex<HashMap<String, (Instant, Vec<CertificateDer<'static>>)>>,
    fetch: fn(&str) -> Result<Vec<u8>, String>,
}

impl Default for Verifier {
    fn default() -> Self {
        Self::new()
    }
}

impl Verifier {
    /// Mozilla's roots, chains downloaded over HTTPS.
    pub fn new() -> Self {
        Self::with(webpki_roots::TLS_SERVER_ROOTS.to_vec(), download)
    }

    pub fn with(anchors: Vec<TrustAnchor<'static>>, fetch: fn(&str) -> Result<Vec<u8>, String>) -> Self {
        Verifier { anchors, cache: Mutex::new(HashMap::new()), fetch }
    }

    /// Check one request. Blocking: may download the chain.
    pub fn check(&self, cert_url: &str, signature_b64: &str, body: &[u8], now: UnixTime) -> Result<(), Refused> {
        if cert_url.is_empty() || signature_b64.is_empty() {
            return Err(Refused::MissingHeaders);
        }
        if !cert_url_ok(cert_url) {
            return Err(Refused::BadCertUrl);
        }
        let signature = base64::engine::general_purpose::STANDARD
            .decode(signature_b64.trim())
            .map_err(|_| Refused::BadSignature)?;
        let chain = self.chain(cert_url.trim())?;
        let result = check_with_chain(&self.anchors, &chain, &signature, body, now);
        if matches!(result, Err(Refused::BadChain(_))) {
            // A chain that went stale in the cache is fetched again next time.
            self.cache.lock().unwrap_or_else(|p| p.into_inner()).remove(cert_url.trim());
        }
        result
    }

    fn chain(&self, url: &str) -> Result<Vec<CertificateDer<'static>>, Refused> {
        {
            let cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
            if let Some((at, chain)) = cache.get(url) {
                if at.elapsed() < CACHE_FOR {
                    return Ok(chain.clone());
                }
            }
        }
        let pem = (self.fetch)(url).map_err(Refused::Download)?;
        let chain = parse_pem(&pem)?;
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        if cache.len() >= CACHE_MAX {
            cache.clear();
        }
        cache.insert(url.to_string(), (Instant::now(), chain.clone()));
        Ok(chain)
    }
}

fn parse_pem(pem: &[u8]) -> Result<Vec<CertificateDer<'static>>, Refused> {
    let chain: Vec<_> = CertificateDer::pem_slice_iter(pem)
        .collect::<Result<_, _>>()
        .map_err(|e| Refused::BadChain(format!("PEM: {e:?}")))?;
    if chain.is_empty() {
        return Err(Refused::BadChain("no certificates".into()));
    }
    Ok(chain)
}

/// Steps 2 and 3 on a chain already in hand.
pub fn check_with_chain(
    anchors: &[TrustAnchor<'_>],
    chain: &[CertificateDer<'_>],
    signature: &[u8],
    body: &[u8],
    now: UnixTime,
) -> Result<(), Refused> {
    let (leaf, intermediates) = chain.split_first().ok_or_else(|| Refused::BadChain("empty".into()))?;
    let cert = EndEntityCert::try_from(leaf).map_err(|e| Refused::BadChain(format!("{e:?}")))?;
    cert.verify_for_usage(CHAIN_ALGS, anchors, intermediates, now, KeyUsage::server_auth(), None, None)
        .map_err(|e| Refused::BadChain(format!("{e:?}")))?;
    let name = ServerName::try_from(SIGNER_NAME).expect("a valid DNS name");
    cert.verify_is_valid_for_subject_name(&name)
        .map_err(|_| Refused::BadChain(format!("not issued to {SIGNER_NAME}")))?;
    cert.verify_signature(algs::RSA_PKCS1_2048_8192_SHA256, body, signature)
        .map_err(|_| Refused::BadSignature)
}

fn download(url: &str) -> Result<Vec<u8>, String> {
    let res = ureq::get(url).timeout(Duration::from_secs(5)).call().map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    res.into_reader().take(MAX_CHAIN_BYTES).read_to_end(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fixtures in tests/alexa/: a made-up root and a leaf issued to
    // echo-api.amazon.com (their private keys were thrown away), a request
    // body signed with that leaf, and Amazon's real chain from 2023.
    const TEST_ROOT: &[u8] = include_bytes!("../../tests/alexa/test-root.pem");
    const TEST_CHAIN: &[u8] = include_bytes!("../../tests/alexa/test-chain.pem");
    const TEST_BODY: &[u8] = include_bytes!("../../tests/alexa/body.json");
    const TEST_SIG: &str = include_str!("../../tests/alexa/body.sig");
    const AMAZON_2023: &[u8] = include_bytes!("../../tests/alexa/echo-api-cert-12.pem");

    fn test_anchors() -> Vec<TrustAnchor<'static>> {
        let root = parse_pem(TEST_ROOT).unwrap().remove(0);
        vec![webpki::anchor_from_trusted_cert(&root).unwrap().to_owned()]
    }

    fn at(unix: u64) -> UnixTime {
        UnixTime::since_unix_epoch(Duration::from_secs(unix))
    }

    /// Inside the test leaf's validity (2026-12-18 to 2046-12-13).
    fn test_now() -> UnixTime {
        at(1_800_000_000)
    }

    fn serve_test_chain(_: &str) -> Result<Vec<u8>, String> {
        Ok(TEST_CHAIN.to_vec())
    }

    const URL: &str = "https://s3.amazonaws.com/echo.api/echo-api-cert.pem";

    #[test]
    fn cert_urls() {
        for ok in [
            "https://s3.amazonaws.com/echo.api/echo-api-cert.pem",
            "HTTPS://s3.amazonaws.com/echo.api/echo-api-cert.pem",
            "https://s3.amazonaws.com:443/echo.api/echo-api-cert.pem",
            "https://s3.amazonaws.com/echo.api/../echo.api/echo-api-cert.pem",
            "https://S3.AMAZONAWS.COM/echo.api/x.pem",
        ] {
            assert!(cert_url_ok(ok), "{ok}");
        }
        for bad in [
            "http://s3.amazonaws.com/echo.api/echo-api-cert.pem",
            "https://s3.amazonaws.com/EcHo.aPi/echo-api-cert.pem",
            "https://s3.amazonaws.com/invalid.path/echo-api-cert.pem",
            "https://s3.amazonaws.com:563/echo.api/echo-api-cert.pem",
            "https://s3.amazonaws.com/echo.api/../evil/cert.pem",
            "https://evil.example/echo.api/cert.pem",
            "https://s3.amazonaws.com.evil.example/echo.api/cert.pem",
            "https://user@s3.amazonaws.com/echo.api/cert.pem",
            "",
        ] {
            assert!(!cert_url_ok(bad), "{bad}");
        }
    }

    #[test]
    fn accepts_a_signed_body() {
        let v = Verifier::with(test_anchors(), serve_test_chain);
        assert_eq!(v.check(URL, TEST_SIG, TEST_BODY, test_now()), Ok(()));
    }

    #[test]
    fn refuses_a_changed_body() {
        let v = Verifier::with(test_anchors(), serve_test_chain);
        let mut body = TEST_BODY.to_vec();
        body[10] ^= 1;
        assert_eq!(v.check(URL, TEST_SIG, &body, test_now()), Err(Refused::BadSignature));
        assert_eq!(v.check(URL, "bm90IGEgc2lnbmF0dXJl", TEST_BODY, test_now()), Err(Refused::BadSignature));
    }

    #[test]
    fn refuses_untrusted_or_expired_chains() {
        // Same chain, but the made-up root is not trusted: Mozilla's roots only.
        let v = Verifier::with(webpki_roots::TLS_SERVER_ROOTS.to_vec(), serve_test_chain);
        assert!(matches!(v.check(URL, TEST_SIG, TEST_BODY, test_now()), Err(Refused::BadChain(_))));
        // Trusted, but long after the leaf expired.
        let v = Verifier::with(test_anchors(), serve_test_chain);
        assert!(matches!(v.check(URL, TEST_SIG, TEST_BODY, at(3_000_000_000)), Err(Refused::BadChain(_))));
    }

    #[test]
    fn refuses_bad_urls_and_missing_headers_without_downloading() {
        fn no_download(_: &str) -> Result<Vec<u8>, String> {
            panic!("downloaded");
        }
        let v = Verifier::with(test_anchors(), no_download);
        assert_eq!(v.check("", TEST_SIG, TEST_BODY, test_now()), Err(Refused::MissingHeaders));
        assert_eq!(v.check(URL, "", TEST_BODY, test_now()), Err(Refused::MissingHeaders));
        assert_eq!(
            v.check("https://evil.example/echo.api/c.pem", TEST_SIG, TEST_BODY, test_now()),
            Err(Refused::BadCertUrl)
        );
    }

    #[test]
    fn amazons_real_chain_leads_to_a_mozilla_root() {
        // Checked as of 2023-06-01, when it was valid. The signature can't be
        // checked without a request Amazon signed, so only the chain is.
        let chain = parse_pem(AMAZON_2023).unwrap();
        let cert = EndEntityCert::try_from(&chain[0]).unwrap();
        cert.verify_for_usage(
            CHAIN_ALGS,
            webpki_roots::TLS_SERVER_ROOTS,
            &chain[1..],
            at(1_685_577_600),
            KeyUsage::server_auth(),
            None,
            None,
        )
        .unwrap();
        cert.verify_is_valid_for_subject_name(&ServerName::try_from(SIGNER_NAME).unwrap()).unwrap();
    }
}
