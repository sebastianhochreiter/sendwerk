//! Organization ownership and retention are explicit, not inferred from email domains.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Owner,
    Admin,
    Member,
    Viewer,
}

impl Role {
    pub fn administer(self) -> bool {
        matches!(self, Self::Owner | Self::Admin)
    }
    pub fn write(self) -> bool {
        !matches!(self, Self::Viewer)
    }
}

/// A policy is copied onto new transfers, so changing a policy cannot silently
/// extend an existing link or erase evidence which was promised to be retained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retention {
    pub max_transfer_days: u8,
    pub metadata_days: u16,
    pub draft_hours: u16,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            max_transfer_days: crate::MAX_DAYS_VALID,
            metadata_days: 30,
            draft_hours: 48,
        }
    }
}

impl Retention {
    pub fn valid(self) -> bool {
        (1..=crate::MAX_DAYS_VALID).contains(&self.max_transfer_days)
            && self.metadata_days <= 3650
            && self.draft_hours <= 8760
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Team {
    pub id: String,
    pub name: String,
    pub members: BTreeMap<String, Role>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Organization {
    pub id: String,
    pub name: String,
    pub members: BTreeMap<String, Role>,
    pub teams: BTreeMap<String, Team>,
    pub retention: Retention,
}

impl Organization {
    pub fn role(&self, user: &str, team: Option<&str>) -> Option<Role> {
        let role = *self.members.get(user)?;
        if let Some(team) = team {
            let team = self.teams.get(team)?;
            if role.administer() {
                return Some(role);
            }
            let team_role = *team.members.get(user)?;
            if role == Role::Viewer || team_role == Role::Viewer {
                return Some(Role::Viewer);
            }
            return Some(Role::Member);
        }
        Some(role)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferOrganization {
    pub organization_id: String,
    pub team_id: Option<String>,
}
