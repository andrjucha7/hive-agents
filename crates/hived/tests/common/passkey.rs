//! A software authenticator: makes the registrations and logins a browser sends.

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::KeySize;
use aws_lc_rs::signature::{
    ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair, RSA_PKCS1_SHA256, RsaKeyPair,
};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ciborium::Value as Cbor;
use hived::passkey::{AuthConfig, FinishRegisterRequest};
use hived::store::Store;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// User present and user verified.
pub const UP_UV: u8 = 0x05;
const ATTESTED: u8 = 0x40;

enum Key {
    Ec(EcdsaKeyPair),
    Rsa(Box<RsaKeyPair>),
}

pub struct Authenticator {
    pub id: String,
    key: Key,
}

/// What one login response claims; the tests change one field at a time.
pub struct Login<'a> {
    pub challenge: &'a str,
    pub kind: &'a str,
    pub origin: &'a str,
    pub rp_id: &'a str,
    pub flags: u8,
    pub count: u32,
}

pub fn b64(bytes: impl AsRef<[u8]>) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

fn client_data(kind: &str, challenge: &str, origin: &str) -> String {
    json!({ "type": kind, "challenge": challenge, "origin": origin }).to_string()
}

fn auth_data(rp_id: &str, flags: u8, count: u32) -> Vec<u8> {
    let mut data = Sha256::digest(rp_id).to_vec();
    data.push(flags);
    data.extend(count.to_be_bytes());
    data
}

impl Authenticator {
    pub fn ec(id: &str) -> Self {
        let key = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_ASN1_SIGNING).unwrap();
        Self { id: b64(id), key: Key::Ec(key) }
    }

    pub fn rsa(id: &str) -> Self {
        let key = RsaKeyPair::generate(KeySize::Rsa2048).unwrap();
        Self { id: b64(id), key: Key::Rsa(Box::new(key)) }
    }

    fn cose_key(&self, pad_rsa_zero: bool) -> Vec<u8> {
        let int = |n: i64| Cbor::Integer(n.into());
        let map = match &self.key {
            Key::Ec(k) => {
                let point = k.public_key().as_ref();
                vec![
                    (int(1), int(2)),
                    (int(3), int(-7)),
                    (int(-1), int(1)),
                    (int(-2), Cbor::Bytes(point[1..33].to_vec())),
                    (int(-3), Cbor::Bytes(point[33..].to_vec())),
                ]
            }
            Key::Rsa(k) => {
                let public = k.public_key();
                let mut n = public.modulus().big_endian_without_leading_zero().to_vec();
                let mut e = public.exponent().big_endian_without_leading_zero().to_vec();
                if pad_rsa_zero {
                    n.insert(0, 0);
                    e.insert(0, 0);
                }
                vec![
                    (int(1), int(3)),
                    (int(3), int(-257)),
                    (int(-1), Cbor::Bytes(n)),
                    (int(-2), Cbor::Bytes(e)),
                ]
            }
        };
        let mut out = Vec::new();
        ciborium::into_writer(&Cbor::Map(map), &mut out).unwrap();
        out
    }

    fn sign(&self, message: &[u8]) -> Vec<u8> {
        let rng = SystemRandom::new();
        match &self.key {
            Key::Ec(k) => k.sign(&rng, message).unwrap().as_ref().to_vec(),
            Key::Rsa(k) => {
                let mut sig = vec![0; k.public_modulus_len()];
                k.sign(&RSA_PKCS1_SHA256, &rng, message, &mut sig).unwrap();
                sig
            }
        }
    }

    /// The body of `/api/auth/register/finish`.
    pub fn register(&self, challenge: &str, origin: &str, rp_id: &str) -> Value {
        self.register_with(challenge, origin, rp_id, 0, self.cose_key(false))
    }

    /// The body of `/api/auth/register/finish` with a chosen initial sign counter.
    pub fn register_with_count(
        &self,
        challenge: &str,
        origin: &str,
        rp_id: &str,
        count: u32,
    ) -> Value {
        self.register_with(challenge, origin, rp_id, count, self.cose_key(false))
    }

    /// The body of `/api/auth/register/finish` with leading 0x00 bytes on RSA n/e.
    pub fn register_with_rsa_leading_zero(
        &self,
        challenge: &str,
        origin: &str,
        rp_id: &str,
    ) -> Value {
        self.register_with(challenge, origin, rp_id, 0, self.cose_key(true))
    }

    /// The body of `/api/auth/register/finish` with custom raw COSE key bytes.
    pub fn register_with(
        &self,
        challenge: &str,
        origin: &str,
        rp_id: &str,
        count: u32,
        cose_key: Vec<u8>,
    ) -> Value {
        let id = URL_SAFE_NO_PAD.decode(&self.id).unwrap();
        let mut data = auth_data(rp_id, UP_UV | ATTESTED, count);
        data.extend([0; 16]);
        data.extend((id.len() as u16).to_be_bytes());
        data.extend(id);
        data.extend(cose_key);
        let text = |s: &str| Cbor::Text(s.into());
        let object = Cbor::Map(vec![
            (text("fmt"), text("none")),
            (text("attStmt"), Cbor::Map(vec![])),
            (text("authData"), Cbor::Bytes(data)),
        ]);
        let mut raw = Vec::new();
        ciborium::into_writer(&object, &mut raw).unwrap();
        json!({
            "credential_id": self.id,
            "public_key": b64(raw),
            "client_data_json": b64(client_data("webauthn.create", challenge, origin)),
        })
    }

    /// The body of `/api/auth/login/finish`.
    pub fn login(&self, l: &Login) -> Value {
        let client = client_data(l.kind, l.challenge, l.origin);
        let data = auth_data(l.rp_id, l.flags, l.count);
        let mut signed = data.clone();
        signed.extend(Sha256::digest(&client));
        json!({
            "credential_id": self.id,
            "client_data_json": b64(client),
            "authenticator_data": b64(data),
            "signature": b64(self.sign(&signed)),
        })
    }
}

/// Registers a first passkey directly in the store; the session token.
pub fn register_first(store: &Store, cfg: &AuthConfig) -> String {
    let challenge = store.issue_challenge("register").unwrap();
    let body =
        Authenticator::ec("cred-1").register(&challenge, "https://kvm8.hosts.example", &cfg.rp_id);
    let req: FinishRegisterRequest = serde_json::from_value(body).unwrap();
    store.finish_passkey_register(&req, cfg).unwrap().1
}
