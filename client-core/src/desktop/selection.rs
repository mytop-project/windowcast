use std::fmt;
use std::str::FromStr;

/// Desktop adapters are ranked independently of their video codecs.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Backend {
    Native,
    Direct,
    Rdp,
    GameStream,
    Vnc,
}

impl Backend {
    pub const ALL: [Self; 5] = [
        Self::Native,
        Self::Direct,
        Self::Rdp,
        Self::GameStream,
        Self::Vnc,
    ];

    /// Whether this build can open the existing, live desktop through this adapter.
    pub fn unavailable_reason(self) -> Option<&'static str> {
        match self {
            Self::Native => Some("Windowcast WebRTC currently streams windows. Its live Desktop path is not connected."),
            Self::Direct => Some("Windowcast Direct does not have a live Desktop session adapter yet."),
            Self::Rdp => Some("RDP is available for a separate remote login, which cannot open the live desktop."),
            Self::Vnc => Some("VNC has no verified connection setup in this viewer yet."),
            Self::GameStream => None,
        }
    }
}

impl fmt::Display for Backend {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Native => "Windowcast WebRTC",
            Self::Direct => "Windowcast Direct",
            Self::Rdp => "RDP",
            Self::GameStream => "GameStream",
            Self::Vnc => "VNC",
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Preference {
    #[default]
    Auto,
    Force(Backend),
}

impl FromStr for Preference {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "webrtc" | "native" => Ok(Self::Force(Backend::Native)),
            "direct" => Ok(Self::Force(Backend::Direct)),
            "rdp" => Ok(Self::Force(Backend::Rdp)),
            "gamestream" => Ok(Self::Force(Backend::GameStream)),
            "vnc" => Ok(Self::Force(Backend::Vnc)),
            _ => Err("Choose auto, webrtc, direct, rdp, gamestream, or vnc.".into()),
        }
    }
}

impl fmt::Display for Preference {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auto => formatter.write_str("Auto"),
            Self::Force(backend) => backend.fmt(formatter),
        }
    }
}

/// Video is always required. Audio and keyboard/mouse are independent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Requirements {
    pub audio: bool,
    pub input: bool,
}

impl Default for Requirements {
    fn default() -> Self {
        Self {
            audio: true,
            input: true,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Candidate {
    pub backend: Backend,
    pub verified: bool,
    pub reachable: bool,
    pub desktop_video: bool,
    pub audio: bool,
    pub input: bool,
}

impl Candidate {
    fn refusal(self, required: Requirements) -> Option<&'static str> {
        if !self.reachable {
            Some("the endpoint is unreachable")
        } else if !self.verified {
            Some("the endpoint identity is unverified")
        } else if !self.desktop_video {
            Some("no compatible live desktop video is advertised")
        } else if required.audio && !self.audio {
            Some("requested audio is unavailable")
        } else if required.input && !self.input {
            Some("requested keyboard and mouse control is unavailable")
        } else {
            None
        }
    }
}

pub(super) fn select(
    preference: Preference,
    required: Requirements,
    installed: &[Candidate],
) -> Result<usize, String> {
    // One candidate per protocol for this logical desktop. An override and
    // recovery must both resolve to one unambiguous, verified endpoint.
    for backend in Backend::ALL {
        if installed
            .iter()
            .filter(|entry| entry.backend == backend)
            .count()
            > 1
        {
            return Err(format!(
                "Multiple endpoints are registered for {backend} on this desktop."
            ));
        }
    }
    match preference {
        Preference::Force(backend) => {
            let (index, candidate) = installed
                .iter()
                .enumerate()
                .find(|(_, entry)| entry.backend == backend)
                .ok_or_else(|| format!("{backend} has no installed live Desktop adapter."))?;
            match candidate.refusal(required) {
                Some(reason) => Err(format!("{backend} cannot open Desktop: {reason}.")),
                None => Ok(index),
            }
        }
        Preference::Auto => installed
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.refusal(required).is_none())
            .min_by_key(|(_, entry)| entry.backend)
            .map(|(index, _)| index)
            .ok_or_else(|| {
                let reasons = installed
                    .iter()
                    .filter_map(|entry| {
                        entry
                            .refusal(required)
                            .map(|reason| format!("{}: {reason}", entry.backend))
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                if reasons.is_empty() {
                    "No live Desktop adapter is installed.".into()
                } else {
                    format!("No compatible Desktop backend. {reasons}.")
                }
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready(backend: Backend) -> Candidate {
        Candidate {
            backend,
            verified: true,
            reachable: true,
            desktop_video: true,
            audio: true,
            input: true,
        }
    }

    #[test]
    fn auto_ranks_eligible_adapters_independent_of_discovery_order() {
        let mut native = ready(Backend::Native);
        let game = ready(Backend::GameStream);
        assert_eq!(
            select(Preference::Auto, Requirements::default(), &[game, native]),
            Ok(1)
        );
        assert_eq!(
            select(Preference::Auto, Requirements::default(), &[native, game]),
            Ok(0)
        );
        native.audio = false;
        assert_eq!(
            select(Preference::Auto, Requirements::default(), &[native, game]),
            Ok(1)
        );
    }

    #[test]
    fn duplicate_endpoints_cannot_shadow_the_verified_candidate() {
        let verified = ready(Backend::Direct);
        let unverified = Candidate {
            verified: false,
            ..verified
        };
        for installed in [[unverified, verified], [verified, unverified]] {
            for preference in [Preference::Auto, Preference::Force(Backend::Direct)] {
                assert!(select(preference, Requirements::default(), &installed)
                    .unwrap_err()
                    .contains("Multiple endpoints"));
            }
        }
    }

    #[test]
    fn auto_skips_unverified_preferred_protocol_and_override_refuses_it() {
        let unverified = Candidate {
            verified: false,
            ..ready(Backend::Direct)
        };
        let installed = [unverified, ready(Backend::GameStream)];
        assert_eq!(
            select(Preference::Auto, Requirements::default(), &installed),
            Ok(1)
        );
        assert!(select(
            Preference::Force(Backend::Direct),
            Requirements::default(),
            &installed
        )
        .unwrap_err()
        .contains("unverified"));
    }

    #[test]
    fn switch_override_refuses_feature_loss_without_falling_back() {
        let mut rdp = ready(Backend::Rdp);
        rdp.audio = false;
        let preference = Preference::Force(Backend::Rdp);
        let installed = [rdp, ready(Backend::GameStream)];
        assert!(select(preference, Requirements::default(), &installed)
            .unwrap_err()
            .contains("audio"));
        assert_eq!(
            select(
                preference,
                Requirements {
                    audio: false,
                    input: true
                },
                &installed
            ),
            Ok(0)
        );
    }

    #[test]
    fn endpoints_need_identity_reachability_and_a_desktop() {
        let mut candidate = ready(Backend::GameStream);
        for invalid in [
            Candidate {
                verified: false,
                ..candidate
            },
            Candidate {
                reachable: false,
                ..candidate
            },
            Candidate {
                desktop_video: false,
                ..candidate
            },
        ] {
            assert!(select(Preference::Auto, Requirements::default(), &[invalid]).is_err());
        }
        candidate.input = false;
        assert!(select(
            Preference::Force(candidate.backend),
            Requirements::default(),
            &[candidate]
        )
        .is_err());
        assert!(select(
            Preference::Force(Backend::Rdp),
            Requirements::default(),
            &[candidate]
        )
        .is_err());
    }
}
