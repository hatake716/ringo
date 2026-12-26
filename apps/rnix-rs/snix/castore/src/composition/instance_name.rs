//! Instance names used in composition config.

use smol_str::SmolStr;
use std::{borrow::Borrow, str::FromStr};

/// The name of an instance in a store composition.
#[derive(Debug, Eq, PartialEq, Hash, Clone, serde::Deserialize, serde::Serialize)]
pub struct InstanceName(SmolStr);

impl InstanceName {
    /// The InstanceName used when parsing from an addr.
    pub const ANONYMOUS: InstanceName = InstanceName(SmolStr::new_inline("anonymous"));
    /// The InstanceName used as the root of the composition.
    pub const ROOT: InstanceName = InstanceName(SmolStr::new_inline("root"));
    /// The InstanceName used in some tests
    #[cfg(any(test, feature = "mocks"))]
    pub const UUT: InstanceName = InstanceName(SmolStr::new_inline("uut"));
}

impl std::fmt::Display for InstanceName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl InstanceName {
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl FromStr for InstanceName {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.starts_with('&') {
            return Err(Error::StartsWithAmpersand);
        }

        Ok(InstanceName(SmolStr::new(s)))
    }
}

impl AsRef<str> for InstanceName {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl Borrow<str> for InstanceName {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

#[derive(thiserror::Error, Clone, Debug)]
pub enum Error {
    #[error("InstanceName should never start with &")]
    StartsWithAmpersand,
}
