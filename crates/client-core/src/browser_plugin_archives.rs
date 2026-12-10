//! Local encrypted archive storage; a receipt does not authorize installation.
use crate::{Client, Error};
use peppy_crypto::{FileKey, decrypt_stream_to_path, encrypt_stream};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::Path,
};
use uuid::Uuid;
use zeroize::Zeroizing;

const MAX_PLAINTEXT: u64 = 32 * 1024 * 1024;
const MAX_CIPHERTEXT: u64 = 33 * 1024 * 1024;
const MAX_TOTAL: u64 = 128 * 1024 * 1024;

type ArchiveRow = (
    Zeroizing<Vec<u8>>,
    Vec<u8>,
    u64,
    u64,
    String,
    SigningEvidence,
);

pub struct ArchiveReceipt {
    pub install_id: Uuid,
    pub object_id: Uuid,
    pub ciphertext_bytes: u64,
    pub retained_ids: Vec<Uuid>,
}

pub struct OpenArchiveReceipt {
    pub plaintext_bytes: u64,
    pub sha256: String,
    pub plugin_id: String,
    pub signing: SigningEvidence,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SigningEvidence {
    pub signature: String,
    pub signer: String,
    pub publisher_key: Option<String>,
}

impl SigningEvidence {
    fn has_valid_shape_for(&self, plugin_id: &str) -> bool {
        !self.signature.is_empty()
            && self.signature.len() <= 128
            && self.signer.len() == 64
            && self
                .signer
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            && match &self.publisher_key {
                None => crate::is_bundled_first_party_plugin(plugin_id),
                Some(key) => {
                    !crate::is_bundled_first_party_plugin(plugin_id)
                        && !key.is_empty()
                        && key.len() <= 4096
                }
            }
    }
}

fn archive_aad(vault: Uuid, install: Uuid, object: Uuid, digest: &[u8; 32]) -> Vec<u8> {
    let mut aad = b"peppy-browser-plugin-archive-v1\0".to_vec();
    aad.extend_from_slice(vault.as_bytes());
    aad.extend_from_slice(install.as_bytes());
    aad.extend_from_slice(object.as_bytes());
    aad.extend_from_slice(digest);
    aad
}

pub(crate) fn initialize(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS browser_plugin_archives(
        object_id TEXT PRIMARY KEY, install_id TEXT NOT NULL UNIQUE, plugin_id TEXT NOT NULL,
        digest BLOB NOT NULL, plaintext_bytes INTEGER NOT NULL, ciphertext_bytes INTEGER NOT NULL,
        object_key BLOB NOT NULL);
        CREATE TABLE IF NOT EXISTS browser_plugin_archive_signing(
        object_id TEXT PRIMARY KEY REFERENCES browser_plugin_archives(object_id),
        version INTEGER NOT NULL, signature TEXT NOT NULL, signer TEXT NOT NULL, publisher_key TEXT)",
    )?;
    Ok(())
}

impl Client {
    /// Stores preverified bytes using serialized worker-owned MEMFS paths in production.
    /// Native tests use disposable exclusive directories. This does not verify or admit plugins;
    /// browser durability requires a checkpoint.
    pub fn store_browser_plugin_archive(
        &self,
        input: &Path,
        output: &Path,
        plugin_id: &str,
        expected_sha256: &str,
        signing: &SigningEvidence,
    ) -> Result<ArchiveReceipt, Error> {
        if !peppy_plugin_identity::valid_plugin_id(plugin_id)
            || !signing.has_valid_shape_for(plugin_id)
            || expected_sha256.len() != 64
            || !expected_sha256
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        {
            return Err(Error::InvalidRequest("plugin archive"));
        }
        let mut store = self.lock()?;
        if store
            .active_epoch
            .is_none_or(|epoch| !store.keys.contains_key(&epoch))
        {
            return Err(Error::KeysUnavailable);
        }
        let meta =
            fs::symlink_metadata(input).map_err(|_| Error::InvalidRequest("plugin archive"))?;
        if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > MAX_PLAINTEXT {
            return Err(Error::InvalidRequest("plugin archive"));
        }
        let mut bytes = Zeroizing::new(vec![0; meta.len() as usize]);
        let mut source = File::open(input).map_err(|_| Error::Storage)?;
        source.read_exact(&mut bytes).map_err(|_| Error::Storage)?;
        let mut extra = Zeroizing::new([0u8; 1]);
        if source.read(&mut *extra).map_err(|_| Error::Storage)? != 0 {
            return Err(Error::InvalidRequest("plugin archive"));
        }
        let digest: [u8; 32] = Sha256::digest(&*bytes).into();
        if crate::media::hex(&digest) != expected_sha256 {
            return Err(Error::InvalidRequest("plugin archive digest"));
        }
        let mut retained_ids = Vec::new();
        let mut total = 0u64;
        {
            let mut stmt = store.conn.prepare(
                "SELECT object_id,ciphertext_bytes FROM browser_plugin_archives ORDER BY object_id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?))
            })?;
            for row in rows {
                let (id, size) = row?;
                let uuid = Uuid::parse_str(&id).map_err(|_| Error::Database)?;
                if uuid.to_string() != id || size == 0 || size > MAX_CIPHERTEXT {
                    return Err(Error::Database);
                }
                total = total.checked_add(size).ok_or(Error::Database)?;
                retained_ids.push(uuid);
            }
        }
        if retained_ids.len() >= 8 || total > MAX_TOTAL {
            return Err(Error::InvalidRequest("plugin archive quota"));
        }
        let install_id = Uuid::new_v4();
        let object_id = Uuid::new_v4();
        let key = FileKey::generate().map_err(|_| Error::Crypto)?;
        let aad = archive_aad(store.config.vault_id.0, install_id, object_id, &digest);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(output).map_err(|_| Error::Storage)?;
        let result = (|| {
            encrypt_stream(&bytes[..], &mut file, &key, &aad).map_err(|_| Error::Crypto)?;
            file.flush().map_err(|_| Error::Storage)?;
            let size = file.metadata().map_err(|_| Error::Storage)?.len();
            if size == 0
                || size > MAX_CIPHERTEXT
                || total.checked_add(size).is_none_or(|sum| sum > MAX_TOTAL)
            {
                return Err(Error::InvalidRequest("plugin archive quota"));
            }
            let key_bytes = Zeroizing::new(key.with_encrypted_reference_bytes(|bytes| *bytes));
            let tx = store.conn.transaction()?;
            tx.execute("INSERT INTO browser_plugin_archives(object_id,install_id,plugin_id,digest,plaintext_bytes,ciphertext_bytes,object_key) VALUES(?,?,?,?,?,?,?)",
                params![object_id.to_string(), install_id.to_string(), plugin_id, &digest[..], bytes.len() as u64, size, &key_bytes[..]])?;
            tx.execute("INSERT INTO browser_plugin_archive_signing(object_id,version,signature,signer,publisher_key) VALUES(?,1,?,?,?)",
                params![object_id.to_string(), signing.signature, signing.signer, signing.publisher_key])?;
            tx.commit()?;
            Ok(ArchiveReceipt {
                install_id,
                object_id,
                ciphertext_bytes: size,
                retained_ids,
            })
        })();
        if result.is_err() {
            let _ = fs::remove_file(output);
        }
        result
    }

    /// Opens into a worker-owned private MEMFS slot, not an installation or trust decision.
    /// Native test callers must use disposable exclusive directories.
    pub fn open_browser_plugin_archive(
        &self,
        input: &Path,
        output: &Path,
        install_id: Uuid,
        object_id: Uuid,
    ) -> Result<OpenArchiveReceipt, Error> {
        let store = self.lock()?;
        if store
            .active_epoch
            .is_none_or(|epoch| !store.keys.contains_key(&epoch))
        {
            return Err(Error::KeysUnavailable);
        }
        let row: Option<ArchiveRow> = store.conn.query_row(
            "SELECT a.object_key,a.digest,a.plaintext_bytes,a.ciphertext_bytes,a.plugin_id,s.signature,s.signer,s.publisher_key FROM browser_plugin_archives a JOIN browser_plugin_archive_signing s ON s.object_id=a.object_id WHERE a.install_id=? AND a.object_id=? AND s.version=1 AND length(CAST(a.plugin_id AS BLOB))<=100 AND length(CAST(s.signature AS BLOB))<=128 AND length(CAST(s.signer AS BLOB))=64 AND (s.publisher_key IS NULL OR length(CAST(s.publisher_key AS BLOB))<=4096)",
            params![install_id.to_string(), object_id.to_string()],
            |row| Ok((Zeroizing::new(row.get(0)?), row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, SigningEvidence { signature: row.get(5)?, signer: row.get(6)?, publisher_key: row.get(7)? })),
        ).optional()?;
        let (key_bytes, digest, plaintext_bytes, ciphertext_bytes, plugin_id, signing) =
            row.ok_or(Error::InvalidRequest("plugin archive"))?;
        let digest: [u8; 32] = digest.try_into().map_err(|_| Error::Database)?;
        if plaintext_bytes == 0
            || plaintext_bytes > MAX_PLAINTEXT
            || ciphertext_bytes == 0
            || ciphertext_bytes > MAX_CIPHERTEXT
            || key_bytes.len() != 32
            || !peppy_plugin_identity::valid_plugin_id(&plugin_id)
            || !signing.has_valid_shape_for(&plugin_id)
        {
            return Err(Error::Database);
        }
        let mut key_array = Zeroizing::new([0u8; 32]);
        key_array.copy_from_slice(&key_bytes);
        let key = FileKey::import_encrypted_reference(*key_array).map_err(|_| Error::Crypto)?;
        let meta =
            fs::symlink_metadata(input).map_err(|_| Error::InvalidRequest("plugin archive"))?;
        if !meta.file_type().is_file() || meta.len() != ciphertext_bytes {
            return Err(Error::InvalidRequest("plugin archive"));
        }
        let source = File::open(input).map_err(|_| Error::Storage)?;
        let aad = archive_aad(store.config.vault_id.0, install_id, object_id, &digest);
        decrypt_stream_to_path(source.take(ciphertext_bytes + 1), output, &key, &aad)
            .map_err(|_| Error::InvalidRequest("plugin archive"))?;
        let checked = (|| {
            let meta = fs::metadata(output).map_err(|_| Error::Storage)?;
            if meta.len() != plaintext_bytes {
                return Err(Error::InvalidRequest("plugin archive"));
            }
            let mut bytes = Zeroizing::new(vec![0u8; 64 * 1024]);
            let mut plain = File::open(output)
                .map_err(|_| Error::Storage)?
                .take(plaintext_bytes + 1);
            let mut hasher = Sha256::new();
            let mut count = 0u64;
            loop {
                let size = match plain.read(&mut bytes) {
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    result => result.map_err(|_| Error::Storage)?,
                };
                if size == 0 {
                    break;
                }
                count += size as u64;
                hasher.update(&bytes[..size]);
            }
            if count != plaintext_bytes || hasher.finalize().as_slice() != digest {
                return Err(Error::InvalidRequest("plugin archive"));
            }
            Ok(OpenArchiveReceipt {
                plaintext_bytes,
                sha256: crate::media::hex(&digest),
                plugin_id,
                signing,
            })
        })();
        if checked.is_err() {
            let _ = fs::remove_file(output);
        }
        checked
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClientConfig, DatabaseKey, DeviceId, VaultId};
    use peppy_crypto::{
        KeyProfile, create_vault_check_header, decrypt_stream_to_path, derive_root_key,
    };

    #[test]
    fn browser_archive_reopens_and_failed_writes_preserve_inventory() {
        let dir = tempfile::tempdir().unwrap();
        let vault = VaultId::new();
        let device = DeviceId::new();
        let config = || ClientConfig {
            database_path: dir.path().join("client.db"),
            vault_id: vault,
            device_id: device,
        };
        let open = || Client::open(config(), DatabaseKey::new(&[7; 32]).unwrap()).unwrap();
        let client = open();
        let input = dir.path().join("input");
        let output = dir.path().join("output");
        let zip = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
        fs::write(&input, zip).unwrap();
        let digest = "8739c76e681f900923b900c9df0ef75cf421d39cabb54650c4b9ad19b6a76d85";
        let signing = SigningEvidence {
            signature: "fixture".into(),
            signer: "a".repeat(64),
            publisher_key: Some("fixture key".into()),
        };
        assert!(matches!(
            client.store_browser_plugin_archive(
                &input,
                &output,
                "com.example.test",
                digest,
                &signing
            ),
            Err(Error::KeysUnavailable)
        ));
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        client.unlock(&profile, &header, "passphrase").unwrap();
        assert!(
            client
                .store_browser_plugin_archive(
                    &input,
                    &output,
                    "com.example.test",
                    &"0".repeat(64),
                    &signing
                )
                .is_err()
        );
        assert!(!output.exists());
        let receipt = client
            .store_browser_plugin_archive(&input, &output, "com.example.test", digest, &signing)
            .unwrap();
        let checked = dir.path().join("checked");
        client
            .lock()
            .unwrap()
            .conn
            .execute(
                "UPDATE browser_plugin_archives SET plaintext_bytes=23 WHERE object_id=?",
                [receipt.object_id.to_string()],
            )
            .unwrap();
        assert!(
            client
                .open_browser_plugin_archive(
                    &output,
                    &checked,
                    receipt.install_id,
                    receipt.object_id
                )
                .is_err()
        );
        assert!(!checked.exists());
        client
            .lock()
            .unwrap()
            .conn
            .execute(
                "UPDATE browser_plugin_archives SET plaintext_bytes=22 WHERE object_id=?",
                [receipt.object_id.to_string()],
            )
            .unwrap();
        assert!(
            client
                .store_browser_plugin_archive(&input, &output, "com.example.test", digest, &signing)
                .is_err()
        );
        client.lock().unwrap().conn.execute_batch(
            "CREATE TRIGGER refuse_archive BEFORE INSERT ON browser_plugin_archives BEGIN SELECT RAISE(ABORT, 'refused'); END",
        ).unwrap();
        let rejected_output = dir.path().join("rejected");
        assert!(
            client
                .store_browser_plugin_archive(
                    &input,
                    &rejected_output,
                    "com.example.test",
                    digest,
                    &signing
                )
                .is_err()
        );
        assert!(!rejected_output.exists());
        client.lock().unwrap().conn.execute_batch(
            "DROP TRIGGER refuse_archive; CREATE TRIGGER refuse_signing BEFORE INSERT ON browser_plugin_archive_signing BEGIN SELECT RAISE(ABORT, 'refused'); END",
        ).unwrap();
        assert!(
            client
                .store_browser_plugin_archive(
                    &input,
                    &rejected_output,
                    "com.example.test",
                    digest,
                    &signing
                )
                .is_err()
        );
        assert!(!rejected_output.exists());
        drop(client);
        let client = open();
        assert!(matches!(
            client.open_browser_plugin_archive(
                &output,
                &checked,
                receipt.install_id,
                receipt.object_id
            ),
            Err(Error::KeysUnavailable)
        ));
        client.unlock(&profile, &header, "passphrase").unwrap();
        let restored = client
            .open_browser_plugin_archive(&output, &checked, receipt.install_id, receipt.object_id)
            .unwrap();
        assert_eq!(restored.signing, signing);
        assert_eq!(restored.plugin_id, "com.example.test");
        fs::remove_file(&checked).unwrap();
        client
            .lock()
            .unwrap()
            .conn
            .execute(
                "UPDATE browser_plugin_archive_signing SET version=2 WHERE object_id=?",
                [receipt.object_id.to_string()],
            )
            .unwrap();
        assert!(
            client
                .open_browser_plugin_archive(
                    &output,
                    &checked,
                    receipt.install_id,
                    receipt.object_id,
                )
                .is_err()
        );
        assert!(!checked.exists());
        client
            .lock()
            .unwrap()
            .conn
            .execute(
                "DELETE FROM browser_plugin_archive_signing WHERE object_id=?",
                [receipt.object_id.to_string()],
            )
            .unwrap();
        assert!(
            client
                .open_browser_plugin_archive(
                    &output,
                    &checked,
                    receipt.install_id,
                    receipt.object_id,
                )
                .is_err()
        );
        assert!(!checked.exists());
        let guard = client.lock().unwrap();
        let (key, stored_digest, count): (Vec<u8>, Vec<u8>, u64) = guard.conn.query_row(
            "SELECT object_key,digest,(SELECT COUNT(*) FROM browser_plugin_archives) FROM browser_plugin_archives WHERE object_id=?",
            [receipt.object_id.to_string()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        ).unwrap();
        assert_eq!(count, 1);
        let key = FileKey::import_encrypted_reference(key.try_into().unwrap()).unwrap();
        let mut aad = b"peppy-browser-plugin-archive-v1\0".to_vec();
        aad.extend_from_slice(vault.0.as_bytes());
        aad.extend_from_slice(receipt.install_id.as_bytes());
        aad.extend_from_slice(receipt.object_id.as_bytes());
        aad.extend_from_slice(&stored_digest);
        let plain = dir.path().join("plain");
        let mut wrong_aad = aad.clone();
        wrong_aad[0] ^= 1;
        let rejected = dir.path().join("wrong-aad");
        assert!(
            decrypt_stream_to_path(File::open(&output).unwrap(), &rejected, &key, &wrong_aad)
                .is_err()
        );
        assert!(!rejected.exists());
        decrypt_stream_to_path(File::open(&output).unwrap(), &plain, &key, &aad).unwrap();
        assert_eq!(fs::read(plain).unwrap().as_slice(), zip);
    }
}
