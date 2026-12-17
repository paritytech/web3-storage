// SPDX-License-Identifier: Apache-2.0

//! Conversions between the generated runtime types and `storage-primitives`.

use crate::api::runtime_types::storage_primitives::{
    AgreementId as RuntimeAgreementId, Role as RuntimeRole, Visibility as RuntimeVisibility,
};

impl From<RuntimeAgreementId> for storage_primitives::AgreementId {
    fn from(id: RuntimeAgreementId) -> Self {
        Self(id.0)
    }
}

impl From<storage_primitives::AgreementId> for RuntimeAgreementId {
    fn from(id: storage_primitives::AgreementId) -> Self {
        Self(id.0)
    }
}

impl From<RuntimeRole> for storage_primitives::Role {
    fn from(role: RuntimeRole) -> Self {
        match role {
            RuntimeRole::Admin => Self::Admin,
            RuntimeRole::Writer => Self::Writer,
            RuntimeRole::Reader => Self::Reader,
        }
    }
}

impl From<RuntimeVisibility> for storage_primitives::Visibility {
    fn from(visibility: RuntimeVisibility) -> Self {
        match visibility {
            RuntimeVisibility::Public => Self::Public,
            RuntimeVisibility::Private => Self::Private,
        }
    }
}
