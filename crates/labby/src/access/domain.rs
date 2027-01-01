use std::fmt;

macro_rules! opaque_id {
    ($name:ident) => {
        #[derive(Clone, Debug, Eq, Hash, PartialEq)]
        pub(super) struct $name(String);

        impl $name {
            pub(super) fn new(value: impl Into<String>) -> Result<Self, DomainError> {
                let value = value.into();
                if value.trim().is_empty() {
                    return Err(DomainError::EmptyId);
                }
                Ok(Self(value))
            }

            pub(super) fn as_str(&self) -> &str {
                &self.0
            }
        }
    };
}

opaque_id!(PrincipalId);
opaque_id!(OrganizationId);
opaque_id!(ProjectId);
opaque_id!(TeamId);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DomainError {
    EmptyId,
    EmptyLoadoutName,
    EmptyTeamName,
    InvalidLoadoutName,
    InvalidTeamName,
    OrganizationMismatch,
    EpochExhausted,
}

impl fmt::Display for DomainError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::EmptyId => "identifier must not be empty",
            Self::EmptyLoadoutName => "loadout name must not be empty",
            Self::EmptyTeamName => "team name must not be empty",
            Self::InvalidLoadoutName => "loadout name must be canonical printable text",
            Self::InvalidTeamName => "team name must be canonical printable text",
            Self::OrganizationMismatch => "access-control records must share an organization",
            Self::EpochExhausted => "authority epoch is exhausted",
        })
    }
}

fn validate_team_name(name: &str) -> Result<(), DomainError> {
    if name.trim().is_empty() {
        return Err(DomainError::EmptyTeamName);
    }
    if name != name.trim() || name.len() > 128 || name.chars().any(char::is_control) {
        return Err(DomainError::InvalidTeamName);
    }
    Ok(())
}

/// Monotonic generation for one durable authority record or policy boundary.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct AuthorityEpoch(u64);

impl AuthorityEpoch {
    pub(super) const INITIAL: Self = Self(0);

    pub(super) const fn get(self) -> u64 {
        self.0
    }

    pub(super) fn from_persisted(value: i64) -> Option<Self> {
        u64::try_from(value).ok().map(Self)
    }

    pub(super) fn advance(&mut self) -> Result<Self, DomainError> {
        self.0 = self.0.checked_add(1).ok_or(DomainError::EpochExhausted)?;
        Ok(*self)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TeamRole {
    Owner,
    Admin,
    Member,
}

impl TeamRole {
    pub(super) const fn as_persisted(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Member => "member",
        }
    }

    pub(crate) const fn as_wire(self) -> &'static str {
        self.as_persisted()
    }

    pub(super) fn from_persisted(value: &str) -> Option<Self> {
        match value {
            "owner" => Some(Self::Owner),
            "admin" => Some(Self::Admin),
            "member" => Some(Self::Member),
            _ => None,
        }
    }

    /// The capability template this Team role expands to.
    pub(crate) const fn role_template(self) -> labby_primitives::access::RoleTemplate {
        match self {
            Self::Owner => labby_primitives::access::RoleTemplate::TeamOwner,
            Self::Admin => labby_primitives::access::RoleTemplate::TeamAdmin,
            Self::Member => labby_primitives::access::RoleTemplate::TeamMember,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TeamStatus {
    Active,
    Suspended,
    DeletionPending,
}

impl TeamStatus {
    pub(super) const fn as_persisted(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Suspended => "suspended",
            Self::DeletionPending => "deletion_pending",
        }
    }

    pub(super) fn from_persisted(value: &str) -> Option<Self> {
        match value {
            "active" => Some(Self::Active),
            "suspended" => Some(Self::Suspended),
            "deletion_pending" => Some(Self::DeletionPending),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MembershipStatus {
    Active,
    Suspended,
}

impl MembershipStatus {
    pub(super) const fn as_persisted(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Suspended => "suspended",
        }
    }

    pub(super) fn from_persisted(value: &str) -> Option<Self> {
        match value {
            "active" => Some(Self::Active),
            "suspended" => Some(Self::Suspended),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Team {
    id: TeamId,
    organization_id: OrganizationId,
    name: String,
    status: TeamStatus,
    policy_epoch: AuthorityEpoch,
    membership_epoch: AuthorityEpoch,
}

impl Team {
    pub(super) fn new(
        id: TeamId,
        organization_id: OrganizationId,
        name: impl Into<String>,
    ) -> Result<Self, DomainError> {
        let name = name.into();
        validate_team_name(&name)?;
        Ok(Self {
            id,
            organization_id,
            name,
            status: TeamStatus::Active,
            policy_epoch: AuthorityEpoch::INITIAL,
            membership_epoch: AuthorityEpoch::INITIAL,
        })
    }

    pub(super) fn id(&self) -> &TeamId {
        &self.id
    }

    pub(super) fn organization_id(&self) -> &OrganizationId {
        &self.organization_id
    }

    pub(super) fn name(&self) -> &str {
        &self.name
    }

    pub(super) const fn status(&self) -> TeamStatus {
        self.status
    }

    pub(super) const fn policy_epoch(&self) -> AuthorityEpoch {
        self.policy_epoch
    }

    pub(super) const fn membership_epoch(&self) -> AuthorityEpoch {
        self.membership_epoch
    }
}

impl std::error::Error for DomainError {}

pub(super) fn validate_loadout_name(loadout_name: &str) -> Result<(), DomainError> {
    if loadout_name.trim().is_empty() {
        return Err(DomainError::EmptyLoadoutName);
    }
    if loadout_name != loadout_name.trim()
        || loadout_name.len() > 128
        || loadout_name.chars().any(char::is_control)
    {
        return Err(DomainError::InvalidLoadoutName);
    }
    Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Organization {
    id: OrganizationId,
}

impl Organization {
    pub(super) fn new(id: OrganizationId) -> Self {
        Self { id }
    }

    pub(super) fn id(&self) -> &OrganizationId {
        &self.id
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Principal {
    id: PrincipalId,
    organization_id: OrganizationId,
}

impl Principal {
    pub(super) fn new(id: PrincipalId, organization_id: OrganizationId) -> Self {
        Self {
            id,
            organization_id,
        }
    }

    pub(super) fn id(&self) -> &PrincipalId {
        &self.id
    }

    pub(super) fn organization_id(&self) -> &OrganizationId {
        &self.organization_id
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Project {
    id: ProjectId,
    organization_id: OrganizationId,
}

impl Project {
    pub(super) fn new(id: ProjectId, organization_id: OrganizationId) -> Self {
        Self {
            id,
            organization_id,
        }
    }

    pub(super) fn id(&self) -> &ProjectId {
        &self.id
    }

    pub(super) fn organization_id(&self) -> &OrganizationId {
        &self.organization_id
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Permission {
    ProjectRead,
    ProjectManage,
    AssetDiscover,
    AssetUse,
    ArtifactUse,
    ArtifactSync,
    ArtifactFollow,
    ArtifactFork,
    ArtifactExport,
    ArtifactReshare,
    /// Upload a new artifact to the team library; does not authorize other mutations.
    ArtifactPublish,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProjectRole {
    Owner,
    Admin,
    Member,
    Viewer,
}

impl ProjectRole {
    const ADMIN_PERMISSIONS: [Permission; 9] = [
        Permission::ProjectRead,
        Permission::ProjectManage,
        Permission::AssetDiscover,
        Permission::AssetUse,
        Permission::ArtifactUse,
        Permission::ArtifactSync,
        Permission::ArtifactFollow,
        Permission::ArtifactFork,
        Permission::ArtifactPublish,
    ];
    const MEMBER_PERMISSIONS: [Permission; 5] = [
        Permission::ProjectRead,
        Permission::AssetDiscover,
        Permission::AssetUse,
        Permission::ArtifactUse,
        Permission::ArtifactPublish,
    ];
    const VIEWER_PERMISSIONS: [Permission; 3] = [
        Permission::ProjectRead,
        Permission::AssetDiscover,
        Permission::ArtifactPublish,
    ];

    pub(crate) const fn permissions(self) -> &'static [Permission] {
        match self {
            Self::Owner | Self::Admin => &Self::ADMIN_PERMISSIONS,
            Self::Member => &Self::MEMBER_PERMISSIONS,
            Self::Viewer => &Self::VIEWER_PERMISSIONS,
        }
    }

    pub(super) fn from_persisted(value: &str) -> Option<Self> {
        match value {
            "owner" => Some(Self::Owner),
            "admin" => Some(Self::Admin),
            "member" => Some(Self::Member),
            "viewer" => Some(Self::Viewer),
            _ => None,
        }
    }

    pub(super) const fn as_persisted(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Member => "member",
            Self::Viewer => "viewer",
        }
    }

    pub(crate) const fn as_wire(self) -> &'static str {
        self.as_persisted()
    }

    /// The stronger of two roles (direct and Team-derived paths combine by maximum).
    pub(super) const fn max_with(self, other: Self) -> Self {
        if other.precedence() > self.precedence() {
            other
        } else {
            self
        }
    }

    /// The capability template this Project role expands to.
    pub(crate) const fn role_template(self) -> labby_primitives::access::RoleTemplate {
        match self {
            Self::Owner => labby_primitives::access::RoleTemplate::ProjectOwner,
            Self::Admin => labby_primitives::access::RoleTemplate::ProjectAdmin,
            Self::Member => labby_primitives::access::RoleTemplate::ProjectMember,
            Self::Viewer => labby_primitives::access::RoleTemplate::ProjectViewer,
        }
    }

    pub(super) const fn precedence(self) -> u8 {
        match self {
            Self::Owner => 4,
            Self::Admin => 3,
            Self::Member => 2,
            Self::Viewer => 1,
        }
    }

    pub(super) const fn max(self, other: Self) -> Self {
        if self.precedence() >= other.precedence() {
            self
        } else {
            other
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ProjectMembership {
    organization_id: OrganizationId,
    principal_id: PrincipalId,
    project_id: ProjectId,
    role: ProjectRole,
}

impl ProjectMembership {
    pub(super) fn new(
        principal: &Principal,
        project: &Project,
        role: ProjectRole,
    ) -> Result<Self, DomainError> {
        if principal.organization_id() != project.organization_id() {
            return Err(DomainError::OrganizationMismatch);
        }
        Ok(Self {
            organization_id: project.organization_id().clone(),
            principal_id: principal.id().clone(),
            project_id: project.id().clone(),
            role,
        })
    }

    pub(super) fn organization_id(&self) -> &OrganizationId {
        &self.organization_id
    }

    pub(super) fn principal_id(&self) -> &PrincipalId {
        &self.principal_id
    }

    pub(super) fn project_id(&self) -> &ProjectId {
        &self.project_id
    }

    pub(super) const fn role(&self) -> ProjectRole {
        self.role
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ProjectLoadout {
    organization_id: OrganizationId,
    project_id: ProjectId,
    loadout_name: String,
}

impl ProjectLoadout {
    pub(super) fn new(
        project: &Project,
        loadout_name: impl Into<String>,
    ) -> Result<Self, DomainError> {
        let loadout_name = loadout_name.into();
        validate_loadout_name(&loadout_name)?;
        Ok(Self {
            organization_id: project.organization_id().clone(),
            project_id: project.id().clone(),
            loadout_name,
        })
    }

    pub(super) fn organization_id(&self) -> &OrganizationId {
        &self.organization_id
    }

    pub(super) fn project_id(&self) -> &ProjectId {
        &self.project_id
    }

    pub(super) fn loadout_name(&self) -> &str {
        &self.loadout_name
    }
}

#[cfg(test)]
mod tests;
