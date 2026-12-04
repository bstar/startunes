//! The Apple Music developer token.
//!
//! An ES256 JWT signed with the MusicKit private key from the Apple Developer
//! portal: header `{alg, kid}`, claims `{iss: team, iat, exp}`. Apple accepts
//! a lifetime of up to six months; these are minted for twelve hours, held in
//! memory only, and re-minted when they near expiry, so a leaked token is
//! short-lived and the key never leaves its file.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::DecodePrivateKey;

pub const LIFETIME: Duration = Duration::from_secs(12 * 3600);
/// Re-mint once less than this remains.
const MARGIN: Duration = Duration::from_secs(600);

pub struct DeveloperToken {
    key: SigningKey,
    team_id: String,
    key_id: String,
    current: Option<(String, SystemTime)>,
}

impl DeveloperToken {
    pub fn from_file(path: &Path, team_id: &str, key_id: &str) -> Result<Self> {
        let pem = std::fs::read_to_string(path)
            .with_context(|| format!("reading MusicKit key {}", path.display()))?;
        Self::from_pem(&pem, team_id, key_id)
    }

    pub fn from_pem(pem: &str, team_id: &str, key_id: &str) -> Result<Self> {
        if team_id.len() != 10 || key_id.len() != 10 {
            bail!("team and key identifiers are ten characters each, as the Developer portal shows them");
        }
        let key = SigningKey::from_pkcs8_pem(pem.trim())
            .map_err(|e| anyhow::anyhow!("not a MusicKit .p8 key: {e}"))?;
        Ok(Self {
            key,
            team_id: team_id.into(),
            key_id: key_id.into(),
            current: None,
        })
    }

    /// A valid token, minting a new one when the held one is near expiry.
    pub fn get(&mut self) -> &str {
        let now = SystemTime::now();
        let fresh = matches!(&self.current, Some((_, exp)) if exp.duration_since(now).unwrap_or_default() > MARGIN);
        if !fresh {
            let token = self.mint(now, LIFETIME);
            self.current = Some((token, now + LIFETIME));
        }
        &self.current.as_ref().expect("minted above").0
    }

    pub fn mint(&self, now: SystemTime, lifetime: Duration) -> String {
        let iat = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let header = serde_json::json!({ "alg": "ES256", "kid": self.key_id, "typ": "JWT" });
        let claims = serde_json::json!({
            "iss": self.team_id,
            "iat": iat,
            "exp": iat + lifetime.as_secs(),
        });
        let signing_input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        // JWS ES256 is the fixed-width r||s form, not DER.
        let sig: Signature = self.key.sign(signing_input.as_bytes());
        format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(sig.to_bytes()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::signature::Verifier;
    use p256::ecdsa::VerifyingKey;
    use p256::pkcs8::{EncodePrivateKey, LineEnding};

    fn test_key() -> (String, VerifyingKey) {
        // Deterministic and obviously not a real key.
        let key = SigningKey::from_slice(&[7u8; 32]).unwrap();
        let pem = key.to_pkcs8_pem(LineEnding::LF).unwrap().to_string();
        (pem, *key.verifying_key())
    }

    #[test]
    fn token_is_a_verifiable_es256_jwt() {
        let (pem, public) = test_key();
        let t = DeveloperToken::from_pem(&pem, "TEAM123456", "KEY1234567").unwrap();
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let jwt = t.mint(now, LIFETIME);
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);

        let header: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
        assert_eq!(header["alg"], "ES256");
        assert_eq!(header["kid"], "KEY1234567");
        let claims: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["iss"], "TEAM123456");
        assert_eq!(claims["iat"], 1_800_000_000u64);
        assert_eq!(claims["exp"], 1_800_000_000u64 + 12 * 3600);

        let raw = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        assert_eq!(raw.len(), 64, "JWS ES256 signatures are raw r||s");
        let sig = Signature::from_slice(&raw).unwrap();
        public
            .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &sig)
            .expect("signature verifies against the key's public half");
    }

    #[test]
    fn identifiers_are_checked() {
        let (pem, _) = test_key();
        assert!(DeveloperToken::from_pem(&pem, "short", "KEY1234567").is_err());
        assert!(DeveloperToken::from_pem("not a key", "TEAM123456", "KEY1234567").is_err());
    }

    #[test]
    fn held_token_is_reused_until_near_expiry() {
        let (pem, _) = test_key();
        let mut t = DeveloperToken::from_pem(&pem, "TEAM123456", "KEY1234567").unwrap();
        let a = t.get().to_string();
        let b = t.get().to_string();
        assert_eq!(a, b);
        t.current.as_mut().unwrap().1 = SystemTime::now() + Duration::from_secs(5);
        assert_ne!(t.get(), "");
        assert!(t.current.as_ref().unwrap().1 > SystemTime::now() + MARGIN);
    }
}
