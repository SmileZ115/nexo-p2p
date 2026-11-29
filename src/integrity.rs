use std::{fs, io, sync::OnceLock};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use subtle::ConstantTimeEq;

use crate::preferences::{config_file, write_config};

const KEY_FILE: &str = "chave-integridade.json";

#[derive(Deserialize, Serialize)]
struct Envelope {
    data: String,
    mac: [u8; 32],
}

fn read<T: DeserializeOwned + Default>(name: &str) -> io::Result<T> {
    let sealed = format!("{name}.verified");
    match read_file(&sealed) {
        Ok(data) => open(name, key()?, &serde_json::from_slice(&data)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if path(&format!("{name}.migrated"))?.try_exists()? {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "O estado local verificado está ausente.",
                ));
            }
            // The first verified write migrates an intact legacy JSON file.
            match read_file(name) {
                Ok(data) => Ok(serde_json::from_slice(&data)?),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(T::default()),
                Err(error) => Err(error),
            }
        }
        Err(error) => Err(error),
    }
}

pub fn load<T>(name: &str) -> io::Result<T>
where
    T: Default + DeserializeOwned + Serialize,
{
    update(name, |_| Ok(false))
}

pub fn update<T>(name: &str, change: impl FnOnce(&mut T) -> io::Result<bool>) -> io::Result<T>
where
    T: Default + DeserializeOwned + Serialize,
{
    let _guard = lock(&format!("{name}.lock"))?;
    let mut value = read(name)?;
    let changed = change(&mut value)?;
    if changed || !path(&format!("{name}.verified"))?.try_exists()? {
        let envelope = seal(name, key()?, &value)?;
        write_config(&format!("{name}.verified"), &envelope)?;
    }
    let marker = format!("{name}.migrated");
    if !path(&marker)?.try_exists()? {
        write_config(&marker, &true)?;
    }
    Ok(value)
}

fn seal(name: &str, key: &[u8; 32], value: &impl Serialize) -> io::Result<Envelope> {
    let data = serde_json::to_string(value)?;
    let mac = digest(name, key, &data);
    Ok(Envelope { data, mac })
}

fn open<T: DeserializeOwned>(name: &str, key: &[u8; 32], sealed: &Envelope) -> io::Result<T> {
    if !bool::from(sealed.mac.ct_eq(&digest(name, key, &sealed.data))) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Falha na verificação de integridade do estado local.",
        ));
    }
    Ok(serde_json::from_str(&sealed.data)?)
}

fn digest(name: &str, key: &[u8; 32], data: &str) -> [u8; 32] {
    let mut hash = blake3::Hasher::new_keyed(key);
    hash.update(b"janjinha/local-state/v1\0");
    hash.update(name.as_bytes());
    hash.update(b"\0");
    hash.update(data.as_bytes());
    *hash.finalize().as_bytes()
}

fn read_file(name: &str) -> io::Result<Vec<u8>> {
    fs::read(path(name)?)
}

fn path(name: &str) -> io::Result<std::path::PathBuf> {
    config_file(name).ok_or_else(|| io::Error::other("Pasta de configuração indisponível."))
}

fn lock(name: &str) -> io::Result<fs::File> {
    let path = path(name)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

fn key() -> io::Result<&'static [u8; 32]> {
    static KEY: OnceLock<[u8; 32]> = OnceLock::new();
    if let Some(key) = KEY.get() {
        return Ok(key);
    }
    let _guard = lock("chave-integridade.lock")?;
    let key = match read_file(KEY_FILE) {
        Ok(data) => serde_json::from_slice(&data)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut key = [0; 32];
            crate::directory::random_bytes(&mut key).map_err(io::Error::other)?;
            write_config(KEY_FILE, &key)?;
            key
        }
        Err(error) => return Err(error),
    };
    Ok(KEY.get_or_init(|| key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authenticates_the_payload_and_state_kind() -> io::Result<()> {
        let key = [7; 32];
        let mut envelope = seal("coins", &key, &145u32)?;
        assert_eq!(open::<u32>("coins", &key, &envelope)?, 145);
        assert!(open::<u32>("hours", &key, &envelope).is_err());
        envelope.data = "9000".into();
        assert!(open::<u32>("coins", &key, &envelope).is_err());
        Ok(())
    }
}
