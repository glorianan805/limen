//! Typed identity of one released write to a shared gfxstream image.
//! Ring-1 command acknowledgements must never satisfy this dependency.

use serde::{Deserialize, Serialize};

/// Matches Limen's local C acquisition ABI, not upstream gfxstream's ABI.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageGeneration {
    pub version: u32,
    pub resource: u32,
    pub producer: u32,
    pub reserved: u32,
    pub instance: u64,
    pub generation: u64,
    pub fence: u64,
}

impl ImageGeneration {
    #[must_use]
    pub const fn valid(self) -> bool {
        self.version == 1
            && self.reserved == 0
            && self.resource != 0
            && self.producer != 0
            && self.instance != 0
            && self.generation != 0
            && self.fence != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_identity_has_no_implicit_or_zero_generation() {
        let token = ImageGeneration {
            version: 1,
            resource: 2,
            producer: 3,
            reserved: 0,
            instance: 4,
            generation: 5,
            fence: 6,
        };
        assert_eq!(std::mem::size_of::<ImageGeneration>(), 40);
        assert!(token.valid());
        assert!(
            !ImageGeneration {
                generation: 0,
                ..token
            }
            .valid()
        );
        assert!(
            !ImageGeneration {
                instance: 0,
                ..token
            }
            .valid()
        );
        assert!(
            !ImageGeneration {
                version: 2,
                ..token
            }
            .valid()
        );
        assert!(
            !ImageGeneration {
                reserved: 1,
                ..token
            }
            .valid()
        );
        assert_ne!(
            ImageGeneration {
                instance: 9,
                ..token
            },
            token
        );
        assert_ne!(
            ImageGeneration {
                generation: 9,
                ..token
            },
            token
        );
    }
}
