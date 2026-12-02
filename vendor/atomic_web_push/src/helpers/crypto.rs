pub mod rand;

use ece::{
    crypto::{Cryptographer, EcKeyComponents, LocalKeyPair, RemotePublicKey},
    *,
};
use hkdf::Hkdf;
use p256::elliptic_curve::sec1::ToSec1Point;
use p256::{PublicKey as StdPublicKey, SecretKey as StdSecretKey};
use rand::rand_bytes;
use sha2::Sha256;
use std::{any::Any, fmt};

const AES_GCM_TAG_LENGTH: usize = 16;

#[derive(Clone, Debug)]
pub struct CryptoRemotePublicKey {
    raw_pub_key: Vec<u8>,
    public_key: StdPublicKey,
}

impl CryptoRemotePublicKey {
    fn from_raw(raw: &[u8]) -> Result<Self> {
        let public_key = StdPublicKey::from_sec1_bytes(raw).map_err(|_| Error::CryptoError)?;
        Ok(CryptoRemotePublicKey {
            raw_pub_key: raw.to_vec(),
            public_key,
        })
    }
}

impl RemotePublicKey for CryptoRemotePublicKey {
    fn as_raw(&self) -> Result<Vec<u8>> {
        Ok(self.raw_pub_key.to_vec())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[derive(Clone)]
pub struct CryptoLocalKeyPair {
    secret_key: StdSecretKey,
}

impl fmt::Debug for CryptoLocalKeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CryptoLocalKeyPair").finish_non_exhaustive()
    }
}

impl CryptoLocalKeyPair {
    fn generate_random() -> Result<Self> {
        Ok(Self {
            secret_key: StdSecretKey::random(&mut ::rand::rng()),
        })
    }

    fn from_raw_components(components: &EcKeyComponents) -> Result<Self> {
        let secret_key =
            StdSecretKey::from_slice(components.private_key()).map_err(|_| Error::CryptoError)?;
        let supplied_public = StdPublicKey::from_sec1_bytes(components.public_key())
            .map_err(|_| Error::CryptoError)?;
        if secret_key.public_key() != supplied_public {
            return Err(Error::CryptoError.into());
        }
        Ok(Self { secret_key })
    }
}

impl LocalKeyPair for CryptoLocalKeyPair {
    fn pub_as_raw(&self) -> Result<Vec<u8>> {
        Ok(self
            .secret_key
            .public_key()
            .to_sec1_point(false)
            .as_bytes()
            .to_vec())
    }

    fn raw_components(&self) -> Result<EcKeyComponents> {
        Ok(EcKeyComponents::new(
            self.secret_key.to_bytes().to_vec(),
            self.pub_as_raw()?,
        ))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub struct LocalCryptographer;
impl Cryptographer for LocalCryptographer {
    fn generate_ephemeral_keypair(&self) -> Result<Box<dyn LocalKeyPair>> {
        Ok(Box::new(CryptoLocalKeyPair::generate_random()?))
    }

    fn import_key_pair(&self, components: &EcKeyComponents) -> Result<Box<dyn LocalKeyPair>> {
        Ok(Box::new(CryptoLocalKeyPair::from_raw_components(
            components,
        )?))
    }

    fn import_public_key(&self, raw: &[u8]) -> Result<Box<dyn RemotePublicKey>> {
        Ok(Box::new(CryptoRemotePublicKey::from_raw(raw)?))
    }

    fn compute_ecdh_secret(
        &self,
        remote: &dyn RemotePublicKey,
        local: &dyn LocalKeyPair,
    ) -> Result<Vec<u8>> {
        let local = local
            .as_any()
            .downcast_ref::<CryptoLocalKeyPair>()
            .ok_or(Error::CryptoError)?;
        let remote = remote
            .as_any()
            .downcast_ref::<CryptoRemotePublicKey>()
            .ok_or(Error::CryptoError)?;

        Ok(local
            .secret_key
            .diffie_hellman(&remote.public_key)
            .raw_secret_bytes()
            .to_vec())
    }

    fn hkdf_sha256(&self, salt: &[u8], secret: &[u8], info: &[u8], len: usize) -> Result<Vec<u8>> {
        let (_, hk) = Hkdf::<Sha256>::extract(Some(salt), secret);
        let mut okm = vec![0u8; len];
        hk.expand(info, &mut okm).unwrap();
        Ok(okm)
    }

    fn aes_gcm_128_encrypt(&self, key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>> {
        use aes_gcm::aead::{Aead, KeyInit};

        if key.len() != 16 || iv.len() != 12 {
            return Err(Error::CryptoError.into());
        }
        let cipher = aes_gcm::Aes128Gcm::new_from_slice(key).map_err(|_| Error::CryptoError)?;
        cipher
            .encrypt(aes_gcm::Nonce::from_slice(iv), data)
            .map_err(|_| Error::CryptoError.into())
    }

    fn aes_gcm_128_decrypt(
        &self,
        key: &[u8],
        iv: &[u8],
        ciphertext_and_tag: &[u8],
    ) -> Result<Vec<u8>> {
        use aes_gcm::aead::{Aead, KeyInit};

        if key.len() != 16 || iv.len() != 12 || ciphertext_and_tag.len() < AES_GCM_TAG_LENGTH {
            return Err(Error::CryptoError.into());
        }
        let cipher = aes_gcm::Aes128Gcm::new_from_slice(key).map_err(|_| Error::CryptoError)?;
        cipher
            .decrypt(aes_gcm::Nonce::from_slice(iv), ciphertext_and_tag)
            .map_err(|_| Error::CryptoError.into())
    }

    fn random_bytes(&self, dest: &mut [u8]) -> Result<()> {
        Ok(rand_bytes(dest)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_ecdh_secret() {
        let crypto = LocalCryptographer {};
        let alice = crypto.generate_ephemeral_keypair().unwrap();
        let bob = crypto.generate_ephemeral_keypair().unwrap();
        let alice_public = CryptoRemotePublicKey::from_raw(&alice.pub_as_raw().unwrap()).unwrap();
        let bob_public = CryptoRemotePublicKey::from_raw(&bob.pub_as_raw().unwrap()).unwrap();

        let alice_shared = crypto
            .compute_ecdh_secret(&bob_public, alice.as_ref())
            .unwrap();
        let bob_shared = crypto
            .compute_ecdh_secret(&alice_public, bob.as_ref())
            .unwrap();
        assert_eq!(alice_shared.len(), 32);
        assert_eq!(alice_shared, bob_shared);
    }

    #[test]
    fn test_aes_gcm_round_trip() {
        let crypto = LocalCryptographer {};
        let key = [7u8; 16];
        let iv = [3u8; 12];
        let plaintext = b"browser interoperability depends on standard aes-gcm";
        let ciphertext = crypto.aes_gcm_128_encrypt(&key, &iv, plaintext).unwrap();
        assert_ne!(ciphertext, plaintext);
        let decrypted = crypto.aes_gcm_128_decrypt(&key, &iv, &ciphertext).unwrap();
        assert_eq!(decrypted, plaintext);
    }
}
