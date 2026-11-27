use std::fmt::{Display, Formatter};

#[derive(
    Debug,
    PartialEq,
    Eq,
    Hash,
    Clone,
    strum::EnumString,
    strum::EnumIter,
    strum::AsRefStr,
    Ord,
    PartialOrd,
)]
#[strum(serialize_all = "snake_case")]
pub enum BackendType {
    Core,
    Unknown,
}

impl Display for BackendType {
    fn fmt(&self, formatter: &mut Formatter) -> std::fmt::Result {
        write!(formatter, "{}", format!("{self:?}").to_lowercase())
    }
}

impl BackendType {
    pub(crate) fn disable_key(&self) -> Option<&str> {
        match self {
            BackendType::Unknown => None,
            _ => Some(self.as_ref()),
        }
    }

    pub(crate) fn guess(s: &str) -> BackendType {
        let prefix = s.split(':').next().unwrap_or(s);
        match prefix {
            "core" => BackendType::Core,
            _ => BackendType::Unknown,
        }
    }

    pub fn is_experimental(&self) -> bool {
        false
    }
}
