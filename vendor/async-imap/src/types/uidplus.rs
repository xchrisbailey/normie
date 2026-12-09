use imap_proto::rfc4315::UidSetMember;

use super::Uid;

/// Expands a list of RFC 4315 [`UidSetMember`]s into individual [`Uid`] values in order.
pub fn expand_uid_set(members: &[UidSetMember]) -> Vec<Uid> {
    let mut out = Vec::new();
    for member in members {
        match member {
            UidSetMember::Uid(u) => out.push(*u),
            UidSetMember::UidRange(range) => out.extend(range.clone()),
        }
    }
    out
}

/// UIDPLUS `APPENDUID` response code data (`[APPENDUID uidvalidity uid-set]`, RFC 4315).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppendUid {
    /// Destination mailbox `UIDVALIDITY`.
    pub uid_validity: u32,
    /// UID(s) assigned to the appended message(s).
    pub uids: Vec<UidSetMember>,
}

impl AppendUid {
    /// Returns the first assigned UID, if present.
    pub fn first_uid(&self) -> Option<Uid> {
        self.uids.first().map(|m| match m {
            UidSetMember::Uid(u) => *u,
            UidSetMember::UidRange(r) => *r.start(),
        })
    }

    /// Expands all assigned UIDs in order.
    pub fn expanded_uids(&self) -> Vec<Uid> {
        expand_uid_set(&self.uids)
    }
}

/// UIDPLUS `COPYUID` response code data (`[COPYUID uidvalidity source-uids dest-uids]`, RFC 4315 / RFC 6851).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyUid {
    /// Destination mailbox `UIDVALIDITY`.
    pub uid_validity: u32,
    /// Source UID(s) in the original mailbox.
    pub source_uids: Vec<UidSetMember>,
    /// Destination UID(s) assigned in the target mailbox.
    pub dest_uids: Vec<UidSetMember>,
}

impl CopyUid {
    /// Expands the destination UIDs in order.
    pub fn dest_uid_list(&self) -> Vec<Uid> {
        expand_uid_set(&self.dest_uids)
    }

    /// Expands the source UIDs in order.
    pub fn source_uid_list(&self) -> Vec<Uid> {
        expand_uid_set(&self.source_uids)
    }

    /// Pairs each source UID with its corresponding destination UID.
    pub fn uid_map(&self) -> Vec<(Uid, Uid)> {
        self.source_uid_list()
            .into_iter()
            .zip(self.dest_uid_list())
            .collect()
    }
}
