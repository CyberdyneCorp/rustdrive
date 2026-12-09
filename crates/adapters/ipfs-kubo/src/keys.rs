//! IPNS keys: an Ed25519 private key (the 32-byte seed sealed in `sites`, decision C18) as
//! the PKCS#8 PEM Kubo's `key/import` reads, and the IPNS name Kubo will give it, computed
//! here so a key already in the keystore can be recognised as the same one.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::SigningKey;
use rustdrive_application::AppError;
use rustdrive_domain::IpnsName;
use zeroize::Zeroizing;

/// The DER prefix of an Ed25519 `PrivateKeyInfo` (RFC 8410) before the 32-byte seed.
const PKCS8_ED25519_PREFIX: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];

/// An Ed25519 seed, checked to be 32 bytes.
pub(crate) fn seed(bytes: &[u8]) -> Result<Zeroizing<[u8; 32]>, AppError> {
    let seed: [u8; 32] = bytes
        .try_into()
        .map_err(|_| AppError::invalid("an IPNS key is a 32-byte Ed25519 seed"))?;
    Ok(Zeroizing::new(seed))
}

/// The PKCS#8 PEM of the key (`key/import?format=pem-pkcs8-cleartext`).
pub(crate) fn pkcs8_pem(seed: &[u8; 32]) -> Zeroizing<String> {
    let mut der = Zeroizing::new(Vec::with_capacity(48));
    der.extend_from_slice(&PKCS8_ED25519_PREFIX);
    der.extend_from_slice(seed);
    let body = Zeroizing::new(STANDARD.encode(der.as_slice()));
    Zeroizing::new(format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
        body.as_str()
    ))
}

/// The IPNS name of the key: a CIDv1 (`libp2p-key`) of the identity multihash of the libp2p
/// public key protobuf, in base36 (multibase `k`), as Kubo prints it with `ipns-base=base36`.
pub(crate) fn ipns_name(seed: &[u8; 32]) -> Result<IpnsName, AppError> {
    let public = SigningKey::from_bytes(seed).verifying_key().to_bytes();
    // `PublicKey { Type: Ed25519, Data: <32 bytes> }`.
    let mut protobuf = vec![0x08, 0x01, 0x12, 0x20];
    protobuf.extend_from_slice(&public);
    // CIDv1, codec libp2p-key (0x72), identity multihash (0x00) of the protobuf.
    let mut cid = vec![0x01, 0x72, 0x00, 0x24];
    cid.extend_from_slice(&protobuf);
    IpnsName::parse(format!("k{}", base36(&cid))).map_err(AppError::internal)
}

/// Lower-case base36 of `bytes`, a leading zero byte written as `0` (multibase `k`).
fn base36(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let zeros = bytes.iter().take_while(|&&b| b == 0).count();
    let mut number: Vec<u8> = bytes[zeros..].to_vec();
    let mut digits = Vec::new();
    while !number.is_empty() {
        let mut remainder = 0u32;
        let mut quotient = Vec::with_capacity(number.len());
        for &byte in &number {
            let value = (remainder << 8) | u32::from(byte);
            let digit = value / 36;
            remainder = value % 36;
            if !(quotient.is_empty() && digit == 0) {
                quotient.push(u8::try_from(digit).unwrap_or_default());
            }
        }
        digits.push(ALPHABET[remainder as usize]);
        number = quotient;
    }
    let mut out = "0".repeat(zeros);
    out.extend(digits.iter().rev().map(|&d| char::from(d)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key generated with `openssl genpkey -algorithm ed25519` and imported into Kubo 0.43.2,
    /// which named it as below.
    const PEM_BODY: &str = "MC4CAQAwBQYDK2VwBCIEIAh4rizZ2KQxCgBm1svTu4guuWX1456diprx85hDZ6NP";
    const KUBO_NAME: &str = "k51qzi5uqu5didyjcvnzex3tk051ezmpuhqjr7cq8zmmq2z8pax03ddbif7v53";

    fn openssl_seed() -> [u8; 32] {
        let der = STANDARD.decode(PEM_BODY).unwrap();
        der[16..].try_into().unwrap()
    }

    #[test]
    fn the_ipns_name_is_the_one_kubo_prints() {
        assert_eq!(ipns_name(&openssl_seed()).unwrap().as_str(), KUBO_NAME);
    }

    #[test]
    fn the_pem_is_the_one_openssl_writes() {
        let pem = pkcs8_pem(&openssl_seed());
        assert_eq!(
            pem.as_str(),
            format!("-----BEGIN PRIVATE KEY-----\n{PEM_BODY}\n-----END PRIVATE KEY-----\n")
        );
    }

    #[test]
    fn seeds_are_32_bytes() {
        assert!(seed(&[7; 32]).is_ok());
        assert!(seed(&[7; 31]).is_err());
        assert!(seed(&[7; 64]).is_err());
    }

    #[test]
    fn base36_keeps_leading_zeros() {
        assert_eq!(base36(&[0, 0, 1]), "001");
        assert_eq!(base36(&[1, 0]), "74");
        assert_eq!(base36(&[]), "");
    }
}
