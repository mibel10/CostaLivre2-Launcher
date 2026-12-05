//! One-session launch options. Do not write Unity preferences or game saves here.

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LowProfile {
    #[default]
    Standard,
    Low,
}

impl LowProfile {
    /// Desktop player options work on Windows and Linux. The project-specific
    /// flag lets a compatible game build also apply its runtime graphics profile.
    pub fn command_args(self) -> &'static [&'static str] {
        match self {
            Self::Standard => &[],
            Self::Low => &[
                "-screen-width",
                "960",
                "-screen-height",
                "540",
                "-screen-fullscreen",
                "0",
                "--cl2-low-profile",
            ],
        }
    }

    pub fn from_enabled(enabled: bool) -> Self {
        if enabled { Self::Low } else { Self::Standard }
    }
}

#[cfg(test)]
mod tests {
    use super::LowProfile;

    #[test]
    fn standard_preserves_default_launch_configuration() {
        assert_eq!(LowProfile::default(), LowProfile::Standard);
        assert!(LowProfile::from_enabled(false).command_args().is_empty());
    }

    #[test]
    fn low_requests_windowed_960x540_and_the_project_profile() {
        let args = LowProfile::from_enabled(true).command_args();
        assert_eq!(
            args,
            [
                "-screen-width",
                "960",
                "-screen-height",
                "540",
                "-screen-fullscreen",
                "0",
                "--cl2-low-profile",
            ]
        );
    }
}
