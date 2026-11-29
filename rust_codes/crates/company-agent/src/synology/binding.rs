//! At-rest format shared with the existing Python NASVault.
use super::Error;
use ring::{
    aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM},
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};
use unicode_casefold::UnicodeCaseFold;
use unicode_normalization::UnicodeNormalization;
use zeroize::{ZeroizeOnDrop, Zeroizing};

#[derive(Serialize, Deserialize, ZeroizeOnDrop)]
pub struct Credentials {
    pub url: String,
    pub account: String,
    pub password: String,
    #[serde(default)]
    pub label: Option<String>,
}
impl Credentials {
    pub fn label(&self) -> &str {
        self.label
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.account)
    }
    pub fn account_hash(&self) -> String {
        let account = self
            .account
            .nfc()
            .collect::<String>()
            .case_fold()
            .collect::<String>();
        format!("{:x}", Sha256::digest(format!("{}\0{}", self.url, account)))
    }
}
fn key(path: &Path) -> Result<LessSafeKey, Error> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| Error::Config)?;
    let md = file.metadata().map_err(|_| Error::Config)?;
    if !md.is_file() || md.permissions().mode() & 0o077 != 0 {
        return Err(Error::Config);
    }
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(33)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Config)?;
    Ok(LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, &bytes).map_err(|_| Error::Config)?,
    ))
}
pub fn decrypt(
    path: &Path,
    owner: &str,
    revision: &str,
    mut ciphertext: Zeroizing<Vec<u8>>,
) -> Result<Credentials, Error> {
    let key = key(path)?;
    let nonce = Nonce::try_assume_unique_for_key(ciphertext.get(..12).ok_or(Error::Binding)?)
        .map_err(|_| Error::Binding)?;
    let plain = key
        .open_in_place(
            nonce,
            Aad::from(format!("{owner}:{revision}").as_bytes()),
            &mut ciphertext[12..],
        )
        .map_err(|_| Error::Binding)?;
    serde_json::from_slice(plain).map_err(|_| Error::Binding)
}
pub fn encrypt(
    path: &Path,
    owner: &str,
    revision: &str,
    credentials: &Credentials,
) -> Result<Vec<u8>, Error> {
    let key = key(path)?;
    let mut nonce = [0; 12];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| Error::Config)?;
    let mut secret = Zeroizing::new(serde_json::to_vec(credentials).map_err(|_| Error::Binding)?);
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::from(format!("{owner}:{revision}").as_bytes()),
        &mut *secret,
    )
    .map_err(|_| Error::Binding)?;
    Ok([nonce.as_slice(), secret.as_slice()].concat())
}
