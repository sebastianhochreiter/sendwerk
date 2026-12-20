//! SAML-free server build. The login page never offers SAML in this build.
use super::*;

pub struct SamlState;

impl SamlState {
    pub fn from_env(_base_url: &str) -> Option<Self> {
        if std::env::var_os("SENDWERK_SAML_IDP_METADATA").is_some() {
            tracing::warn!("SAML is configured but this binary was built without SAML");
        }
        None
    }
}

pub(crate) async fn metadata() -> StatusCode {
    StatusCode::NOT_IMPLEMENTED
}

pub(crate) async fn start() -> StatusCode {
    StatusCode::NOT_IMPLEMENTED
}

pub(crate) async fn acs() -> StatusCode {
    StatusCode::NOT_IMPLEMENTED
}
