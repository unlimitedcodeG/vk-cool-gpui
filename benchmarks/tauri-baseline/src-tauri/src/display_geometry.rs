//! Logical presentation dimensions are separate from USB wire dimensions.
use crate::usb_display::DisplayTarget;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Orientation {
    #[default]
    Auto,
    Landscape,
    Portrait,
    LandscapeFlipped,
    PortraitFlipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub width: u32,
    pub height: u32,
    pub rotation: u16,
}

pub fn resolve(target: &DisplayTarget, orientation: Orientation) -> Geometry {
    let rotation = match orientation {
        Orientation::Auto => target.mount_rotation,
        Orientation::Landscape | Orientation::LandscapeFlipped => {
            if target.width < target.height {
                90
            } else {
                0
            }
        }
        Orientation::Portrait | Orientation::PortraitFlipped => {
            if target.width >= target.height {
                90
            } else {
                0
            }
        }
    };
    let rotation = if matches!(
        orientation,
        Orientation::LandscapeFlipped | Orientation::PortraitFlipped
    ) {
        (rotation + 180) % 360
    } else {
        rotation
    };
    let (width, height) = if rotation == 90 || rotation == 270 {
        (target.height, target.width)
    } else {
        (target.width, target.height)
    };
    Geometry {
        width,
        height,
        rotation,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DisplayView {
    pub id: String,
    pub width: u32,
    pub height: u32,
    pub rotation: u16,
}

pub fn views(
    targets: &[DisplayTarget],
    orientations: &BTreeMap<String, Orientation>,
) -> Vec<DisplayView> {
    targets
        .iter()
        .map(|target| {
            let g = resolve(
                target,
                orientations.get(&target.id).copied().unwrap_or_default(),
            );
            DisplayView {
                id: target.id.clone(),
                width: g.width,
                height: g.height,
                rotation: g.rotation,
            }
        })
        .collect()
}

/// Rotate a logical RGB565 frame into the unchanged native USB framebuffer.
/// Destination storage is allocated once per display, not once per frame.
pub fn rotate_rgb565(
    source: &[u8],
    width: u32,
    height: u32,
    rotation: u16,
    destination: &mut [u8],
) {
    assert_eq!(source.len(), (width * height * 2) as usize);
    assert_eq!(source.len(), destination.len());
    if rotation == 0 {
        destination.copy_from_slice(source);
        return;
    }
    let output_width = if rotation == 90 || rotation == 270 {
        height
    } else {
        width
    };
    for y in 0..height {
        for x in 0..width {
            let (xx, yy) = match rotation {
                90 => (height - 1 - y, x),
                180 => (width - 1 - x, height - 1 - y),
                270 => (y, width - 1 - x),
                _ => unreachable!("rotation must be a multiple of 90 degrees"),
            };
            let src = ((y * width + x) * 2) as usize;
            let dst = ((yy * output_width + xx) * 2) as usize;
            destination[dst..dst + 2].copy_from_slice(&source[src..src + 2]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_quarter_turns_preserve_labelled_non_square_pixels() {
        let source: Vec<_> = (1u16..=6).flat_map(u16::to_le_bytes).collect();
        for (angle, expected) in [
            (0, [1, 2, 3, 4, 5, 6]),
            (90, [4, 1, 5, 2, 6, 3]),
            (180, [6, 5, 4, 3, 2, 1]),
            (270, [3, 6, 2, 5, 1, 4]),
        ] {
            let mut output = vec![0; source.len()];
            rotate_rgb565(&source, 3, 2, angle, &mut output);
            let values: Vec<_> = output
                .chunks_exact(2)
                .map(|p| u16::from_le_bytes([p[0], p[1]]))
                .collect();
            assert_eq!(values, expected, "angle {angle}");
        }
    }
    #[test]
    fn mounted_vk03_is_landscape_but_portrait_and_reverse_are_selectable() {
        let target = DisplayTarget {
            id: "vk03".into(),
            name: "VK03".into(),
            width: 360,
            height: 960,
            mount_rotation: 90,
        };
        assert_eq!(
            resolve(&target, Orientation::Auto),
            Geometry {
                width: 960,
                height: 360,
                rotation: 90
            }
        );
        assert_eq!(
            resolve(&target, Orientation::Portrait),
            Geometry {
                width: 360,
                height: 960,
                rotation: 0
            }
        );
        assert_eq!(
            resolve(&target, Orientation::LandscapeFlipped),
            Geometry {
                width: 960,
                height: 360,
                rotation: 270
            }
        );
        assert_eq!(
            resolve(&target, Orientation::PortraitFlipped),
            Geometry {
                width: 360,
                height: 960,
                rotation: 180
            }
        );
    }
    #[test]
    fn orientation_is_per_display_and_old_configs_can_default_to_auto() {
        let orientations: BTreeMap<String, Orientation> =
            serde_json::from_str(r#"{"panel-a":"portrait","panel-b":"landscape_flipped"}"#)
                .unwrap();
        assert_eq!(orientations["panel-a"], Orientation::Portrait);
        assert_eq!(orientations["panel-b"], Orientation::LandscapeFlipped);
        let old: crate::compositor::DisplayConfig = serde_json::from_str("{}").unwrap();
        assert!(old.screen_orientations.is_empty());
    }
}
