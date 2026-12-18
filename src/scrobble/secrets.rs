//! Keep reusable bearer tokens and the Last.fm shared secret out of database
//! backups. Bind each ciphertext to its listener and destination.
use crate::library::Db;
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use std::io::Write;

const ERROR: &str = "Could not access the scrobbling key";

fn key(db: &Db, create: bool) -> Result<aead::LessSafeKey, &'static str> {
    let path = db.path().with_extension("scrobble.key");
    if create && !path.exists() {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut bytes = [0; 32];
        SystemRandom::new().fill(&mut bytes).map_err(|_| ERROR)?;
        options
            .open(&path)
            .and_then(|mut file| file.write_all(&bytes))
            .map_err(|_| ERROR)?;
    }
    let bytes = std::fs::read(path).map_err(|_| ERROR)?;
    let key = aead::UnboundKey::new(&aead::CHACHA20_POLY1305, &bytes).map_err(|_| ERROR)?;
    Ok(aead::LessSafeKey::new(key))
}

pub(super) fn seal(db: &Db, context: &str, value: &str) -> Result<Vec<u8>, &'static str> {
    let mut nonce = [0; aead::NONCE_LEN];
    SystemRandom::new().fill(&mut nonce).map_err(|_| ERROR)?;
    let mut data = value.as_bytes().to_owned();
    key(db, true)?
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(context.as_bytes()),
            &mut data,
        )
        .map_err(|_| ERROR)?;
    data.extend_from_slice(&nonce);
    Ok(data)
}

pub(super) fn open(db: &Db, context: &str, mut data: Vec<u8>) -> Result<String, &'static str> {
    let split = data.len().checked_sub(aead::NONCE_LEN).ok_or(ERROR)?;
    let (ciphertext, nonce) = data.split_at_mut(split);
    let nonce = aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| ERROR)?;
    let plaintext = key(db, false)?
        .open_in_place(nonce, aead::Aad::from(context.as_bytes()), ciphertext)
        .map_err(|_| ERROR)?;
    String::from_utf8(plaintext.to_vec()).map_err(|_| ERROR)
}
