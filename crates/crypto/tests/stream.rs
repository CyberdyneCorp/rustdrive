//! Behavior of the segmented blob format through the public API.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    reason = "test code"
)]

use proptest::prelude::*;
use rustdrive_crypto::{
    CipherKind, CryptoError, Decryptor, Dek, Encryptor, EncryptorState, Header, Layout,
    SegmentCipher, decrypt, encrypt,
};

const CIPHERS: [CipherKind; 2] = [CipherKind::XChaCha20Poly1305, CipherKind::Aes256Gcm];
const SEG: usize = 64;

fn header(cipher: CipherKind, segment: usize) -> Header {
    Header::generate(cipher, 1)
        .unwrap()
        .with_segment_size(u32::try_from(segment).unwrap())
        .unwrap()
}

fn data(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 7 % 256) as u8).collect()
}

/// A blob with three full segments and a 10-byte final segment, plus its pieces.
struct Fixture {
    dek: Dek,
    header: Header,
    plain: Vec<u8>,
    blob: Vec<u8>,
}

impl Fixture {
    fn new(cipher: CipherKind) -> Self {
        let dek = Dek::generate().unwrap();
        let header = header(cipher, SEG);
        let plain = data(3 * SEG + 10);
        let blob = encrypt(&dek, header.clone(), &plain).unwrap();
        Self {
            dek,
            header,
            plain,
            blob,
        }
    }

    fn segment(&self, i: u64) -> std::ops::Range<usize> {
        let r = Layout::of(&self.header)
            .segment_range(i, self.plain.len() as u64)
            .unwrap();
        r.start as usize..r.end as usize
    }

    fn decrypt(&self, blob: &[u8]) -> Result<Vec<u8>, CryptoError> {
        decrypt(&self.dek, blob)
    }
}

#[test]
fn round_trip_at_segment_edges() {
    for cipher in CIPHERS {
        let dek = Dek::generate().unwrap();
        for len in [0, 1, SEG - 1, SEG, SEG + 1, 2 * SEG, 3 * SEG + 5] {
            let header = header(cipher, SEG);
            let plain = data(len);
            let blob = encrypt(&dek, header.clone(), &plain).unwrap();
            assert_eq!(
                blob.len() as u64,
                Layout::of(&header).ciphertext_len(len as u64)
            );
            assert_eq!(decrypt(&dek, &blob).unwrap(), plain, "{cipher:?} len {len}");
        }
    }
}

#[test]
fn round_trip_with_default_one_mib_segments() {
    let dek = Dek::generate().unwrap();
    let header = Header::generate(CipherKind::XChaCha20Poly1305, 9).unwrap();
    let plain = data((5 << 20) / 2);
    let blob = encrypt(&dek, header, &plain).unwrap();
    assert_eq!(Header::decode(&blob).unwrap().segment_size(), 1 << 20);
    assert_eq!(decrypt(&dek, &blob).unwrap(), plain);
}

#[test]
fn ciphertext_does_not_contain_the_plaintext() {
    let dek = Dek::generate().unwrap();
    let plain = b"a very recognizable plaintext marker".repeat(8);
    let blob = encrypt(&dek, header(CipherKind::XChaCha20Poly1305, SEG), &plain).unwrap();
    assert!(!blob.windows(16).any(|w| plain.windows(16).any(|p| p == w)));
}

#[test]
fn streaming_matches_one_shot_for_any_chunking() {
    let dek = Dek::generate().unwrap();
    let header = header(CipherKind::Aes256Gcm, SEG);
    let plain = data(5 * SEG + 3);
    let expected = encrypt(&dek, header.clone(), &plain).unwrap();
    for chunk in [1, 7, SEG, SEG + 1, 1000] {
        let mut blob = header.encode();
        let mut encryptor = Encryptor::new(&dek, header.clone());
        for piece in plain.chunks(chunk) {
            encryptor.update(piece, &mut blob).unwrap();
        }
        encryptor.finish(&mut blob).unwrap();
        assert_eq!(blob, expected, "chunk {chunk}");

        let mut out = Vec::new();
        let mut decryptor = Decryptor::new(&dek, header.clone());
        for piece in blob[header.encoded_len()..].chunks(chunk) {
            decryptor.update(piece, &mut out).unwrap();
        }
        decryptor.finish(&mut out).unwrap();
        assert_eq!(out, plain);
    }
}

#[test]
fn truncation_is_detected() {
    for cipher in CIPHERS {
        let f = Fixture::new(cipher);
        let last = f.segment(3);
        let cases = [
            f.blob[..last.start].to_vec(),             // final segment removed
            f.blob[..f.blob.len() - 1].to_vec(),       // one byte short
            f.blob[..f.header.encoded_len()].to_vec(), // header only
            f.blob[..f.segment(1).start].to_vec(),     // cut after a full segment
        ];
        for blob in cases {
            assert_eq!(
                f.decrypt(&blob),
                Err(CryptoError::Integrity),
                "{cipher:?} len {}",
                blob.len()
            );
        }
    }
}

#[test]
fn extension_is_detected() {
    for cipher in CIPHERS {
        let f = Fixture::new(cipher);
        let mut one_byte = f.blob.clone();
        one_byte.push(0);
        let mut repeated_final = f.blob.clone();
        repeated_final.extend_from_slice(&f.blob[f.segment(3)]);
        let mut repeated_full = f.blob.clone();
        repeated_full.extend_from_slice(&f.blob[f.segment(0)]);
        for blob in [one_byte, repeated_final, repeated_full] {
            assert_eq!(f.decrypt(&blob), Err(CryptoError::Integrity), "{cipher:?}");
        }
    }
}

#[test]
fn swapped_segments_are_detected() {
    for cipher in CIPHERS {
        let f = Fixture::new(cipher);
        let (a, b) = (f.segment(0), f.segment(1));
        let mut blob = f.blob.clone();
        blob[a.clone()].copy_from_slice(&f.blob[b.clone()]);
        blob[b].copy_from_slice(&f.blob[a]);
        assert_eq!(f.decrypt(&blob), Err(CryptoError::Integrity), "{cipher:?}");
    }
}

#[test]
fn segments_from_another_blob_are_rejected() {
    let f = Fixture::new(CipherKind::XChaCha20Poly1305);
    let other = encrypt(&f.dek, header(CipherKind::XChaCha20Poly1305, SEG), &f.plain).unwrap();
    let mut blob = f.blob.clone();
    let seg = f.segment(1);
    blob[seg.clone()].copy_from_slice(&other[seg]);
    assert_eq!(f.decrypt(&blob), Err(CryptoError::Integrity));
}

#[test]
fn every_bit_flip_is_detected() {
    for cipher in CIPHERS {
        let f = Fixture::new(cipher);
        for byte in 0..f.blob.len() {
            for bit in [0, 3, 7] {
                let mut blob = f.blob.clone();
                blob[byte] ^= 1 << bit;
                let result = f.decrypt(&blob);
                if byte >= f.header.encoded_len() {
                    assert_eq!(result, Err(CryptoError::Integrity), "byte {byte} bit {bit}");
                } else {
                    assert!(result.is_err(), "header byte {byte} bit {bit}");
                }
            }
        }
    }
}

#[test]
fn wrong_key_is_rejected() {
    let f = Fixture::new(CipherKind::Aes256Gcm);
    assert_eq!(
        decrypt(&Dek::generate().unwrap(), &f.blob),
        Err(CryptoError::Integrity)
    );
}

#[test]
fn decrypt_segment_binds_index_and_final_flag() {
    let f = Fixture::new(CipherKind::XChaCha20Poly1305);
    let cipher = SegmentCipher::new(&f.dek, f.header.clone());
    let seg1 = &f.blob[f.segment(1)];
    assert_eq!(
        cipher.decrypt_segment(1, false, seg1).unwrap(),
        &f.plain[SEG..2 * SEG]
    );
    assert_eq!(
        cipher.decrypt_segment(2, false, seg1),
        Err(CryptoError::Integrity)
    );
    assert_eq!(
        cipher.decrypt_segment(1, true, seg1),
        Err(CryptoError::Integrity)
    );
    let last = &f.blob[f.segment(3)];
    assert_eq!(
        cipher.decrypt_segment(3, true, last).unwrap(),
        &f.plain[3 * SEG..]
    );
    assert_eq!(
        cipher.decrypt_segment(3, false, last),
        Err(CryptoError::Integrity)
    );
    assert_eq!(
        cipher.decrypt_segment(0, true, &[0; 8]),
        Err(CryptoError::Integrity)
    );
    assert_eq!(
        cipher.decrypt_segment(1 << 32, false, seg1),
        Err(CryptoError::TooLarge)
    );
}

#[test]
fn resumed_encryption_is_byte_identical() {
    for cipher in CIPHERS {
        let dek = Dek::generate().unwrap();
        let header = header(cipher, SEG);
        let plain = data(7 * SEG + 9);
        let expected = encrypt(&dek, header.clone(), &plain).unwrap();

        let mut blob = header.encode();
        let mut encryptor = Encryptor::new(&dek, header);
        let mut offset = 0;
        for chunk in plain.chunks(2 * SEG) {
            if chunk.len() < 2 * SEG {
                encryptor.update(chunk, &mut blob).unwrap();
                break;
            }
            encryptor.update(chunk, &mut blob).unwrap();
            offset += chunk.len() as u64;
            let saved = encryptor.checkpoint().unwrap();
            assert_eq!(saved.plaintext_offset(), offset);
            assert_eq!(saved.ciphertext_offset(), blob.len() as u64);
            let restored = EncryptorState::from_bytes(&saved.to_bytes()).unwrap();
            assert_eq!(restored, saved);
            encryptor = Encryptor::resume(&dek, restored, offset).unwrap();
        }
        encryptor.finish(&mut blob).unwrap();
        assert_eq!(blob, expected, "{cipher:?}");
    }
}

#[test]
fn misaligned_checkpoint_and_resume_are_rejected() {
    let dek = Dek::generate().unwrap();
    let mut encryptor = Encryptor::new(&dek, header(CipherKind::XChaCha20Poly1305, SEG));
    encryptor.update(&data(SEG + 3), &mut Vec::new()).unwrap();
    assert_eq!(
        encryptor.checkpoint().unwrap_err(),
        CryptoError::UnalignedCheckpoint { buffered: 3 }
    );
    encryptor.update(&data(SEG - 3), &mut Vec::new()).unwrap();
    let state = encryptor.checkpoint().unwrap();
    assert_eq!(state.next_segment(), 2);
    assert_eq!(
        Encryptor::resume(&dek, state.clone(), 100).unwrap_err(),
        CryptoError::OffsetMismatch {
            expected: 2 * SEG as u64,
            actual: 100
        }
    );
    assert!(Encryptor::resume(&dek, state, 2 * SEG as u64).is_ok());
}

#[test]
fn malformed_encryptor_state_is_rejected() {
    let state = Encryptor::new(
        &Dek::generate().unwrap(),
        header(CipherKind::Aes256Gcm, SEG),
    )
    .checkpoint()
    .unwrap()
    .to_bytes();
    let mut bad_version = state.clone();
    bad_version[0] = 2;
    let mut trailing = state.clone();
    trailing.push(0);
    for bad in [
        vec![],
        state[..5].to_vec(),
        state[..state.len() - 1].to_vec(),
        bad_version,
        trailing,
    ] {
        assert!(EncryptorState::from_bytes(&bad).is_err());
    }
}

/// Regression: an out-of-range counter used to parse, and `plaintext_offset` then
/// overflowed (a panic in debug builds) inside `Encryptor::resume`.
#[test]
fn encryptor_state_with_oversized_counter_is_rejected() {
    let dek = Dek::generate().unwrap();
    let state = Encryptor::new(&dek, header(CipherKind::XChaCha20Poly1305, SEG))
        .checkpoint()
        .unwrap()
        .to_bytes();
    let with_counter = |counter: u64| {
        let mut bytes = state.clone();
        bytes[1..9].copy_from_slice(&counter.to_be_bytes());
        EncryptorState::from_bytes(&bytes)
    };
    for counter in [u64::from(u32::MAX) + 1, u64::MAX] {
        assert_eq!(with_counter(counter), Err(CryptoError::MalformedState));
    }
    let largest = with_counter(u64::from(u32::MAX)).unwrap();
    assert_eq!(largest.plaintext_offset(), u64::from(u32::MAX) * SEG as u64);
    assert!(largest.ciphertext_offset() > largest.plaintext_offset());
}

#[test]
fn resume_with_another_dek_is_rejected() {
    let dek = Dek::generate().unwrap();
    let mut encryptor = Encryptor::new(&dek, header(CipherKind::Aes256Gcm, SEG));
    encryptor.update(&data(SEG), &mut Vec::new()).unwrap();
    let state = encryptor.checkpoint().unwrap();
    let other = Dek::generate().unwrap();
    assert_eq!(
        Encryptor::resume(&other, state.clone(), SEG as u64).unwrap_err(),
        CryptoError::KeyMismatch
    );
    let mut tampered = state.to_bytes();
    tampered[9] ^= 1;
    let tampered = EncryptorState::from_bytes(&tampered).unwrap();
    assert_eq!(
        Encryptor::resume(&dek, tampered, SEG as u64).unwrap_err(),
        CryptoError::KeyMismatch
    );
    assert!(Encryptor::resume(&dek, state, SEG as u64).is_ok());
}

fn decrypt_range(
    dek: &Dek,
    header: &Header,
    blob: &[u8],
    range: std::ops::Range<u64>,
    len: u64,
) -> Vec<u8> {
    let layout = Layout::of(header);
    let span = layout.ciphertext_range_for(range, len).unwrap();
    let cipher = SegmentCipher::new(dek, header.clone());
    let mut plain = Vec::new();
    for i in span.segments.clone() {
        let r = layout.segment_range(i, len).unwrap();
        let bytes = &blob[r.start as usize..r.end as usize];
        assert!(span.ciphertext.contains(&r.start) && r.end <= span.ciphertext.end);
        plain.extend(
            cipher
                .decrypt_segment(i, layout.is_last(i, len), bytes)
                .unwrap(),
        );
    }
    plain[span.skip as usize..(span.skip + span.len) as usize].to_vec()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn prop_round_trip_and_ranges(
        plain in proptest::collection::vec(any::<u8>(), 0..1500),
        segment in 16usize..200,
        chunk in 1usize..300,
        aes in any::<bool>(),
        a in any::<u64>(),
        b in any::<u64>(),
    ) {
        let cipher = if aes { CipherKind::Aes256Gcm } else { CipherKind::XChaCha20Poly1305 };
        let dek = Dek::generate().unwrap();
        let header = header(cipher, segment);
        let len = plain.len() as u64;

        let mut blob = header.encode();
        let mut encryptor = Encryptor::new(&dek, header.clone());
        for piece in plain.chunks(chunk) {
            encryptor.update(piece, &mut blob).unwrap();
        }
        encryptor.finish(&mut blob).unwrap();

        let layout = Layout::of(&header);
        prop_assert_eq!(blob.len() as u64, layout.ciphertext_len(len));
        prop_assert_eq!(layout.plaintext_len(blob.len() as u64), Ok(len));
        prop_assert_eq!(decrypt(&dek, &blob).unwrap(), plain.clone());

        if len > 0 {
            let start = a % len;
            let end = start + 1 + b % (len - start);
            let got = decrypt_range(&dek, &header, &blob, start..end, len);
            prop_assert_eq!(&got[..], &plain[start as usize..end as usize]);
        }
    }
}
