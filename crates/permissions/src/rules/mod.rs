//! Action kinds, rules, and policy storage.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{Verdict, glob_matches};

mod action;
mod bounded;
mod command;
mod defaults;
mod grant;
mod paths;
mod policy;
mod rule;
mod settings;

pub use action::*;
pub use bounded::bounded_rules;
pub use command::*;
pub use defaults::*;
pub use grant::*;
pub use paths::*;
pub use policy::*;
pub use rule::*;
pub use settings::{
    ProjectSettings, Settings, load_settings, load_user_approvals, path_for, record_access_grant,
    record_allowance, user_approval_path, user_approval_root,
};
