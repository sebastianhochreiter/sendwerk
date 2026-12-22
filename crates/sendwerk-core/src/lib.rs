//! Domain model for Sendwerk.
//!
//! The model follows the behaviour of FileSender 3.x where it is visible to
//! clients and users: chunk grids of 5 MiB, transfer validity of 7 days by
//! default and at most 20, download limits where zero means unlimited, and a
//! transfer that can only become available once every chunk of every file has
//! arrived.

pub mod chunk;
pub mod digest;
pub mod ids;
pub mod organization;
pub mod request;
pub mod transfer;
pub mod voucher;

pub use chunk::{ChunkError, ChunkGrid};
pub use digest::sha256_hex;
pub use ids::{FileId, TransferId};
pub use request::{FileRequest, MAX_REQUEST_DAYS, RequestError, RequestRules};
pub use transfer::{
    CODE_LENGTH, CODE_MAX_ATTEMPTS, CODE_TTL_SECONDS, DEFAULT_DAYS_VALID, DownloadPolicy,
    FileEntry, MAX_DAYS_VALID, MAX_REFERENCE_CHARS, RecipientGrant, Transfer, TransferError,
    TransferState, Validity, ValidityError,
};
pub use voucher::{
    MAX_VOUCHER_DAYS, MAX_VOUCHER_LABEL_CHARS, MAX_VOUCHER_USES, Voucher, VoucherError,
};

pub use organization::{Organization, Retention, Role, Team, TransferOrganization};
