use super::*;
use sendwerk_core::{Organization, Role};

const ORGANIZATIONS: TableDefinition<&str, &str> = TableDefinition::new("organizations");

#[derive(Debug, thiserror::Error)]
pub enum OrganizationError {
    #[error("organization not found")]
    NotFound,
    #[error("organization access denied")]
    Forbidden,
    #[error("{0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Db(#[from] DbError),
}

impl Store {
    pub(crate) fn ensure_organization_tables(&self) -> Result<(), DbError> {
        let write = self.database.begin_write()?;
        {
            write.open_table(ORGANIZATIONS)?;
        }
        write.commit()?;
        Ok(())
    }

    pub fn organization(&self, id: &str) -> Result<Option<Organization>, DbError> {
        let read = self.database.begin_read()?;
        let table = read.open_table(ORGANIZATIONS)?;
        table
            .get(id)?
            .map(|value| serde_json::from_str(value.value()).map_err(DbError::from))
            .transpose()
    }

    pub fn organizations_for(&self, user: &str) -> Result<Vec<Organization>, DbError> {
        let read = self.database.begin_read()?;
        let table = read.open_table(ORGANIZATIONS)?;
        let mut result = Vec::new();
        for row in table.iter()? {
            let (_, value) = row?;
            let org: Organization = serde_json::from_str(value.value())?;
            if org.members.contains_key(user) {
                result.push(org);
            }
        }
        Ok(result)
    }

    pub fn create_organization(&self, org: &Organization) -> Result<(), DbError> {
        let write = self.database.begin_write()?;
        {
            let mut table = write.open_table(ORGANIZATIONS)?;
            if table.get(org.id.as_str())?.is_some() {
                return Err(DbError::Backend("organization already exists".into()));
            }
            table.insert(org.id.as_str(), serde_json::to_string(org)?.as_str())?;
        }
        write.commit()?;
        Ok(())
    }

    /// Authorization and change run under the same write transaction. No stale
    /// admin snapshot can restore a membership removed by a concurrent request.
    pub fn modify_organization(
        &self,
        id: &str,
        actor: &str,
        change: impl FnOnce(&mut Organization, Role) -> Result<(), OrganizationError>,
    ) -> Result<Organization, OrganizationError> {
        let write = self.database.begin_write().map_err(DbError::from)?;
        let org = {
            let mut table = write.open_table(ORGANIZATIONS).map_err(DbError::from)?;
            let raw = table
                .get(id)
                .map_err(DbError::from)?
                .map(|v| v.value().to_owned())
                .ok_or(OrganizationError::NotFound)?;
            let mut org: Organization = serde_json::from_str(&raw).map_err(DbError::from)?;
            let role = org
                .role(actor, None)
                .filter(|r| r.administer())
                .ok_or(OrganizationError::Forbidden)?;
            change(&mut org, role)?;
            table
                .insert(
                    id,
                    serde_json::to_string(&org).map_err(DbError::from)?.as_str(),
                )
                .map_err(DbError::from)?;
            org
        };
        write.commit().map_err(DbError::from)?;
        Ok(org)
    }
}

pub(super) fn read_in_write(
    write: &redb::WriteTransaction,
    id: &str,
) -> Result<Option<Organization>, DbError> {
    let table = write.open_table(ORGANIZATIONS)?;
    table
        .get(id)?
        .map(|v| serde_json::from_str(v.value()).map_err(DbError::from))
        .transpose()
}
