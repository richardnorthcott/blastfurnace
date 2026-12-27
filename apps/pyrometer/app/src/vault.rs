// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Keys live in the system's secure store (Keychain, Windows Credential
//! Manager, Secret Service), one entry each, and nowhere else.

use anyhow::{Context, Result};

const SERVICE: &str = "com.enfour.pyrometer";

#[derive(Clone, Copy)]
pub enum Kind {
    Admin,
    Test,
}

fn name(id: &str, kind: Kind) -> String {
    match kind {
        Kind::Admin => format!("{id}/admin"),
        Kind::Test => format!("{id}/test"),
    }
}

// Development only: a computer without a secure store (a build container)
// can still run the app. Release builds don't have this.
#[cfg(debug_assertions)]
mod memory {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};
    pub static ON: LazyLock<bool> =
        LazyLock::new(|| std::env::var_os("PYROMETER_MEMORY_VAULT").is_some());
    pub static MAP: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);
}

pub fn put(id: &str, kind: Kind, secret: &str) -> Result<()> {
    #[cfg(debug_assertions)]
    if *memory::ON {
        memory::MAP
            .lock()
            .unwrap()
            .insert(name(id, kind), secret.into());
        return Ok(());
    }
    keyring::Entry::new(SERVICE, &name(id, kind))
        .and_then(|e| e.set_password(secret))
        .context("The key couldn't be put in this computer's secure store")
}

pub fn get(id: &str, kind: Kind) -> Result<Option<String>> {
    #[cfg(debug_assertions)]
    if *memory::ON {
        return Ok(memory::MAP.lock().unwrap().get(&name(id, kind)).cloned());
    }
    match keyring::Entry::new(SERVICE, &name(id, kind)).and_then(|e| e.get_password()) {
        Ok(k) => Ok(Some(k)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e).context("The key couldn't be read from this computer's secure store"),
    }
}

pub fn delete(id: &str, kind: Kind) -> Result<()> {
    #[cfg(debug_assertions)]
    if *memory::ON {
        memory::MAP.lock().unwrap().remove(&name(id, kind));
        return Ok(());
    }
    match keyring::Entry::new(SERVICE, &name(id, kind)).and_then(|e| e.delete_credential()) {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e).context("The key couldn't be removed from this computer's secure store"),
    }
}
