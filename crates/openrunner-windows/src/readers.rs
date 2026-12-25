//! Who may read a file, by the access list the file has.
//!
//! A secret file may be read by its owner, by the account of the service and
//! by the accounts that manage the machine. Any other account that the list
//! lets read makes the file open to others.

/// The accounts that may read a secret file beside its owner: the system,
/// the network service, the administrators and the owner rights.
const TRUSTED: [&str; 4] = ["S-1-5-18", "S-1-5-20", "S-1-5-32-544", "S-1-3-4"];

/// The account that stands for every user.
pub const EVERYONE: &str = "S-1-1-0";

/// The rights that let an account read the data of a file: the read right
/// itself, the generic read and the generic all.
const READS: u32 = 0x1 | 0x8000_0000 | 0x1000_0000;

/// An entry of an access list that allows rights to an account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    /// The account as its security identifier in text form.
    pub account: String,
    pub rights: u32,
    /// Whether the entry is only handed on to the files of a directory and
    /// does not hold for the object itself.
    pub inherit_only: bool,
}

/// The first account that `grants` lets read a file and that may not read a
/// secret file. `own` holds the accounts of the file itself: its owner and
/// the account that runs this process. A file without a list (`None`) is
/// open to everyone; a file with an empty list is open to no one.
#[must_use]
pub fn other_reader(own: &[&str], grants: Option<&[Grant]>) -> Option<String> {
    let Some(grants) = grants else {
        return Some(EVERYONE.to_owned());
    };
    grants
        .iter()
        .filter(|grant| !grant.inherit_only && grant.rights & READS != 0)
        .map(|grant| grant.account.as_str())
        .find(|account| !is_trusted(own, account))
        .map(str::to_owned)
}

/// Whether `account` is one of the accounts `own` or one of those that
/// manage the machine and the service.
#[must_use]
pub fn is_trusted(own: &[&str], account: &str) -> bool {
    own.contains(&account) || TRUSTED.contains(&account)
}

/// The name under which the machine `computer` knows the account that a
/// service has as `account`. `None` for the system itself, which a service
/// names with a word that is no account.
#[must_use]
pub fn full_name(account: &str, computer: &str) -> Option<String> {
    if account.eq_ignore_ascii_case("LocalSystem") {
        return None;
    }
    Some(match account.strip_prefix(r".\") {
        Some(user) => format!(r"{computer}\{user}"),
        None => account.to_owned(),
    })
}

#[cfg(test)]
#[path = "readers_tests.rs"]
mod tests;
