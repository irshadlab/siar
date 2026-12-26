//! RFC 8439 §2.8.2 AEAD vector. ChaCha20-Poly1305 is deterministic for a given key, nonce and AAD,
//! so anything sealed before the move to `chacha20poly1305` 0.11 must still open, and what is
//! sealed now must match the standard byte for byte. This pins that.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};

fn hex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap()).collect()
}

#[test]
fn rfc8439_aead_vector() {
    let key: Vec<u8> = (0x80u8..=0x9f).collect();
    let nonce: [u8; 12] = hex("070000004041424344454647").try_into().unwrap();
    let aad = hex("50515253c0c1c2c3c4c5c6c7");
    let pt = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
    let cipher = ChaCha20Poly1305::new_from_slice(&key).unwrap();
    let sealed = cipher
        .encrypt(&Nonce::from(nonce), Payload { msg: pt, aad: &aad })
        .unwrap();
    let (ct, tag) = sealed.split_at(sealed.len() - 16);
    assert_eq!(&ct[..16], &hex("d31a8d34648e60db7b86afbc53ef7ec2")[..]);
    assert_eq!(tag, &hex("1ae10b594f09e26a7e902ecbd0600691")[..]);
    let opened = cipher
        .decrypt(&Nonce::from(nonce), Payload { msg: &sealed, aad: &aad })
        .unwrap();
    assert_eq!(opened, pt);
    // Any change to the AAD or the ciphertext must fail authentication.
    assert!(cipher.decrypt(&Nonce::from(nonce), Payload { msg: &sealed, aad: b"x" }).is_err());
}
