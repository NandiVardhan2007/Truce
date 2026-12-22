use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use truce_core::Secret;

use crate::HubError;

/// Only this hash of a token is ever stored. Tokens are 256 random bits, so a
/// plain hash is enough: there is nothing to guess.
#[derive(Clone, Copy)]
pub struct TokenHash(pub [u8; 32]);

impl TokenHash {
    pub fn of(token: &Secret) -> Self {
        Self(Sha256::digest(token.0.as_bytes()).into())
    }

    /// Compares in constant time.
    pub fn matches(&self, token: &Secret) -> bool {
        self.0.ct_eq(&Self::of(token).0).into()
    }
}

pub fn random_hex(bytes: usize) -> Result<String, HubError> {
    let mut buffer = vec![0; bytes];
    getrandom::fill(&mut buffer)?;
    Ok(buffer.iter().map(|b| format!("{b:02x}")).collect())
}

pub fn new_token() -> Result<Secret, HubError> {
    Ok(Secret(random_hex(32)?))
}
