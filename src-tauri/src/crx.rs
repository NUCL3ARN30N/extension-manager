//! Packs an unpacked extension into a signed crx file, the format Chromium installs.

use std::fs;
use std::io::{Cursor, Write};
use std::path::Path;

use base64::{Engine, prelude::BASE64_STANDARD};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use serde_json::Value;
use sha2::{Digest, Sha256};
use zip::{ZipWriter, write::SimpleFileOptions};

use crate::error::{Error, Result, err};
use crate::package::add_dir;

/// Turns the raw point of a P-256 key into the usual public key format (SubjectPublicKeyInfo).
const PUBLIC_KEY_PREFIX: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48,
    0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

/// The key of an extension. Its ID in the browser follows from it.
pub struct Key {
    pair: EcdsaKeyPair,
    random: SystemRandom,
}

fn key_error(e: impl std::fmt::Display) -> Error {
    err("direct", e)
}

impl Key {
    /// Returns the key together with its private part for saving.
    pub fn generate() -> Result<(Self, Vec<u8>)> {
        let random = SystemRandom::new();
        let private =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &random).map_err(key_error)?;
        Ok((Self::load(private.as_ref())?, private.as_ref().to_vec()))
    }

    pub fn load(private: &[u8]) -> Result<Self> {
        let random = SystemRandom::new();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, private, &random)
            .map_err(key_error)?;
        Ok(Self { pair, random })
    }

    fn public(&self) -> Vec<u8> {
        [&PUBLIC_KEY_PREFIX, self.pair.public_key().as_ref()].concat()
    }

    pub fn id(&self) -> String {
        id_of(&self.public())
    }

    /// The form for "key" in a manifest.json
    pub fn public_base64(&self) -> String {
        BASE64_STANDARD.encode(self.public())
    }

    /// Wraps a zip in the signed header of version 3 of the format.
    fn sign(&self, zip: &[u8]) -> Result<Vec<u8>> {
        let public = self.public();
        let signed_data = field(1, &Sha256::digest(&public)[..16]);
        let mut message = b"CRX3 SignedData\0".to_vec();
        message.extend((signed_data.len() as u32).to_le_bytes());
        message.extend(&signed_data);
        message.extend(zip);
        let signature = self.pair.sign(&self.random, &message).map_err(key_error)?;

        let proof = [field(1, &public), field(2, signature.as_ref())].concat();
        // 3 is sha256_with_ecdsa, 10000 is signed_header_data
        let header = [field(3, &proof), field(10000, &signed_data)].concat();
        let mut crx = b"Cr24".to_vec();
        crx.extend(3u32.to_le_bytes());
        crx.extend((header.len() as u32).to_le_bytes());
        crx.extend(header);
        crx.extend(zip);
        Ok(crx)
    }
}

/// 32 letters from a to p, one for each half byte of the hash
fn id_of(bytes: &[u8]) -> String {
    Sha256::digest(bytes)[..16].iter().flat_map(|b| [b >> 4, b & 15]).map(|n| (b'a' + n) as char).collect()
}

/// The ID Chromium gives an extension that is loaded from this folder: from its key if it has
/// one, or else from the path.
pub fn unpacked_id(dir: &Path) -> Option<String> {
    let text = fs::read(dir.join("manifest.json")).ok()?;
    let manifest: Value = serde_json::from_slice(text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&text)).ok()?;
    if let Some(key) = manifest["key"].as_str() {
        let lines = key.lines().filter(|line| !line.starts_with("-----"));
        let plain: String = lines.flat_map(str::chars).filter(|c| !c.is_whitespace()).collect();
        return Some(id_of(&BASE64_STANDARD.decode(plain).ok()?));
    }
    Some(id_of(&path_bytes(&dir.to_string_lossy())))
}

#[cfg(windows)]
fn path_bytes(path: &str) -> Vec<u8> {
    let mut path = path.replace('/', "\\");
    if path.as_bytes().get(1) == Some(&b':') {
        path[..1].make_ascii_uppercase();
    }
    path.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

#[cfg(not(windows))]
fn path_bytes(path: &str) -> Vec<u8> {
    path.as_bytes().to_vec()
}

/// A protocol buffer field with bytes.
fn field(number: u32, data: &[u8]) -> Vec<u8> {
    let mut out = varint(number << 3 | 2);
    out.extend(varint(data.len() as u32));
    out.extend(data);
    out
}

fn varint(mut n: u32) -> Vec<u8> {
    let mut out = Vec::new();
    while n > 127 {
        out.push(n as u8 & 127 | 128);
        n >>= 7;
    }
    out.push(n as u8);
    out
}

/// Packs the folder. Returns the file and the version the browser will see.
pub fn pack(dir: &Path, key: &Key, previous: Option<&str>) -> Result<(Vec<u8>, String)> {
    let text = fs::read(dir.join("manifest.json"))?;
    let mut manifest: Value = serde_json::from_slice(text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&text))
        .map_err(|e| err("noManifest", e))?;
    let object = manifest.as_object_mut().ok_or_else(|| err("noManifest", ""))?;
    // The key decides about the ID, and updates come from here
    object.remove("key");
    object.remove("update_url");
    let real = object.get("version").and_then(Value::as_str).unwrap_or("0").to_owned();
    let version = next_version(&real, previous);
    if version != real {
        object.insert("version".into(), version.clone().into());
        object.entry("version_name").or_insert(real.into());
    }

    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer.start_file("manifest.json", SimpleFileOptions::default()).map_err(|e| err("io", e))?;
    writer.write_all(&serde_json::to_vec_pretty(&manifest).map_err(|e| err("io", e))?)?;
    add_dir(&mut writer, dir, "", &|name| name != "manifest.json")?;
    let zip = writer.finish().map_err(|e| err("io", e))?.into_inner();
    Ok((key.sign(&zip)?, version))
}

/// Chromium ignores a version that is not higher than the installed one. For older versions and
/// for new code with the same version, this counts up the last one instead.
fn next_version(real: &str, previous: Option<&str>) -> String {
    let parse = |version: &str| {
        let mut parts = [0u32; 4];
        for (part, text) in parts.iter_mut().zip(version.split('.')) {
            *part = text.parse().unwrap_or(0);
        }
        parts
    };
    let Some(previous) = previous.map(parse).filter(|previous| parse(real) <= *previous) else {
        return real.to_owned();
    };
    let mut parts = previous;
    for part in parts.iter_mut().rev() {
        if *part < 65535 {
            *part += 1;
            break;
        }
        *part = 0;
    }
    parts.map(|part| part.to_string()).join(".")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::{Package, tests::temp};
    use ring::signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey};

    #[test]
    fn counts_versions_up() {
        assert_eq!(next_version("1.2", None), "1.2");
        assert_eq!(next_version("1.3", Some("1.2.9.9")), "1.3");
        assert_eq!(next_version("1.2", Some("1.2")), "1.2.0.1");
        assert_eq!(next_version("1.2", Some("1.2.0.1")), "1.2.0.2");
        assert_eq!(next_version("0.9", Some("1.2.3")), "1.2.3.1");
        assert_eq!(next_version("1.10", Some("1.9")), "1.10");
        assert_eq!(next_version("1.2.3.4", Some("1.2.3.65535")), "1.2.4.0");
    }

    #[test]
    fn packs_and_signs() {
        let dir = temp("crx");
        fs::create_dir(dir.join("js")).unwrap();
        fs::write(dir.join("js/a.js"), "a").unwrap();
        fs::write(
            dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"A","version":"1.0","key":"k","update_url":"https://x"}"#,
        )
        .unwrap();
        let (key, private) = Key::generate().unwrap();
        assert_eq!(Key::load(&private).unwrap().id(), key.id());
        assert_eq!(key.id().len(), 32);

        let (crx, version) = pack(&dir, &key, Some("2.0")).unwrap();
        assert_eq!(version, "2.0.0.1");
        assert_eq!(Package::open(&crx).unwrap().version(), "2.0.0.1");
        let target = dir.join("out");
        Package::open(&crx).unwrap().unpack(&target).unwrap();
        let manifest: Value = serde_json::from_slice(&fs::read(target.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest["version_name"], "1.0");
        assert!(manifest["key"].is_null() && manifest["update_url"].is_null());
        assert!(target.join("js/a.js").exists());

        // Check the signature the way a browser does
        let header_len = u32::from_le_bytes(crx[8..12].try_into().unwrap()) as usize;
        let (header, zip) = crx[12..].split_at(header_len);
        let signed_data = field(1, &Sha256::digest(key.public())[..16]);
        assert!(header.ends_with(&signed_data));
        let mut message = b"CRX3 SignedData\0".to_vec();
        message.extend((signed_data.len() as u32).to_le_bytes());
        message.extend(&signed_data);
        message.extend(zip);
        let public = key.public();
        let after_key = header.windows(public.len()).position(|w| w == public).unwrap() + public.len();
        let signature = &header[after_key + 2..after_key + 2 + header[after_key + 1] as usize];
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, &public[26..]).verify(&message, signature).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }
}
