//! The saved login: encrypted for this Windows account, readable by the owner only elsewhere.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::{fs, io};

use grammers_session::storages::MemorySession;
use grammers_session::types::{DcOption, PeerId, PeerInfo, UpdateState, UpdatesState};
use grammers_session::{BoxFuture, Session};

use crate::platform::{protect, unprotect};

const KEY: usize = 256;

/// Everything stays in memory except the datacenter keys, which are what "being logged in" is.
pub struct Vault {
    memory: MemorySession,
    me: Mutex<Option<PeerId>>,
    path: PathBuf,
    saved: Mutex<Vec<u8>>,
}

pub fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => unprotect(&bytes).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Written next to the target first, so a crash never leaves half a file.
pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temp = path.with_extension("tmp");
    fs::write(&temp, protect(bytes)?)?;
    fs::rename(temp, path)
}

impl Vault {
    pub async fn open(path: PathBuf) -> io::Result<Self> {
        let saved = read(&path)?.unwrap_or_default();
        let memory = MemorySession::default();
        if let Some((&home, keys)) = saved.split_first() {
            let (entries, rest) = keys.as_chunks::<{ KEY + 1 }>();
            if !rest.is_empty() {
                return Err(io::Error::other("the saved login is damaged"));
            }
            memory
                .set_home_dc_id(home.into())
                .await
                .map_err(io::Error::other)?;
            for entry in entries {
                let id = entry[0].into();
                if let Some(mut dc) = memory.dc_option(id).map_err(io::Error::other)? {
                    dc.auth_key = entry[1..].try_into().ok();
                    memory.set_dc_option(&dc).await.map_err(io::Error::other)?;
                }
            }
        }
        Ok(Vault {
            memory,
            me: Mutex::default(),
            path,
            saved: Mutex::new(saved),
        })
    }

    fn save(&self) -> io::Result<()> {
        let mut bytes = vec![self.home_dc_id()? as u8];
        // Telegram accounts only ever live in datacenters 1 to 5.
        for id in 1..=5 {
            if let Some(key) = self.dc_option(id)?.and_then(|dc| dc.auth_key) {
                bytes.push(id as u8);
                bytes.extend_from_slice(&key);
            }
        }
        let mut saved = self.saved.lock().unwrap();
        if *saved != bytes {
            write(&self.path, &bytes)?;
            *saved = bytes;
        }
        Ok(())
    }
}

impl Session for Vault {
    type Error = io::Error;

    fn home_dc_id(&self) -> io::Result<i32> {
        self.memory.home_dc_id().map_err(io::Error::other)
    }

    fn set_home_dc_id(&self, dc_id: i32) -> BoxFuture<'_, io::Result<()>> {
        Box::pin(async move {
            self.memory
                .set_home_dc_id(dc_id)
                .await
                .map_err(io::Error::other)?;
            self.save()
        })
    }

    fn dc_option(&self, dc_id: i32) -> io::Result<Option<DcOption>> {
        self.memory.dc_option(dc_id).map_err(io::Error::other)
    }

    fn set_dc_option(&self, dc: &DcOption) -> BoxFuture<'_, io::Result<()>> {
        let dc = dc.clone();
        Box::pin(async move {
            self.memory
                .set_dc_option(&dc)
                .await
                .map_err(io::Error::other)?;
            self.save()
        })
    }

    fn peer(&self, peer: PeerId) -> BoxFuture<'_, io::Result<Option<PeerInfo>>> {
        Box::pin(async move {
            // MemorySession does not know the "logged-in user" alias.
            let id = if peer == PeerId::self_user() {
                *self.me.lock().unwrap()
            } else {
                Some(peer)
            };
            match id {
                Some(id) => self.memory.peer(id).await.map_err(io::Error::other),
                None => Ok(None),
            }
        })
    }

    fn cache_peer(&self, peer: PeerInfo) -> BoxFuture<'_, io::Result<()>> {
        if let PeerInfo::User {
            is_self: Some(true),
            ..
        } = peer
        {
            *self.me.lock().unwrap() = Some(peer.id());
        }
        Box::pin(async move { self.memory.cache_peer(peer).await.map_err(io::Error::other) })
    }

    fn updates_state(&self) -> BoxFuture<'_, io::Result<UpdatesState>> {
        Box::pin(async move { self.memory.updates_state().await.map_err(io::Error::other) })
    }

    fn set_update_state(&self, update: UpdateState) -> BoxFuture<'_, io::Result<()>> {
        Box::pin(async move {
            self.memory
                .set_update_state(update)
                .await
                .map_err(io::Error::other)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn login_survives_a_restart_and_is_not_readable() {
        let dir = std::env::temp_dir().join(format!("tg-vault-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("login");

        let vault = Vault::open(path.clone()).await.unwrap();
        let mut dc = vault.dc_option(4).unwrap().unwrap();
        dc.auth_key = Some([0x5a; KEY]);
        vault.set_dc_option(&dc).await.unwrap();
        vault.set_home_dc_id(4).await.unwrap();

        let again = Vault::open(path.clone()).await.unwrap();
        assert_eq!(again.home_dc_id().unwrap(), 4);
        assert_eq!(again.dc_option(4).unwrap(), Some(dc));
        assert_eq!(again.dc_option(2).unwrap().unwrap().auth_key, None);

        let raw = fs::read(&path).unwrap();
        if cfg!(windows) {
            assert!(
                !raw.windows(16).any(|w| w == [0x5a; 16]),
                "key is in the clear"
            );
        }
        fs::write(&path, &raw[..raw.len() - 1]).unwrap();
        assert!(Vault::open(path).await.is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn finds_the_logged_in_user() {
        let vault = Vault::open("does-not-exist".into()).await.unwrap();
        assert_eq!(vault.peer(PeerId::self_user()).await.unwrap(), None);
        let me = PeerInfo::User {
            id: 7,
            auth: None,
            bot: None,
            is_self: Some(true),
        };
        vault.cache_peer(me.clone()).await.unwrap();
        assert_eq!(vault.peer(PeerId::self_user()).await.unwrap(), Some(me));
    }
}
