//! The ext-image-copy-capture route as a [`DesktopBackend`]: whole outputs
//! on sway and other compositors that offer the ext protocols. KWin 6.8 does
//! not (`docs/KWIN-PROBE.md`).

use std::time::Duration;

use super::{CaptureError, DesktopBackend, Frame, Monitor, MonitorCapture, PixelFormat};
use crate::capture::Capture;

pub struct ExtBackend;

impl DesktopBackend for ExtBackend {
    fn name(&self) -> &'static str {
        "ext-image-copy"
    }

    fn monitors(&self) -> Result<Vec<Monitor>, CaptureError> {
        let names = Capture::output_names().map_err(|e| CaptureError::Unavailable(e.to_string()))?;
        Ok(names
            .into_iter()
            .map(|name| Monitor {
                id: name.clone(),
                name,
                size: None,
            })
            .collect())
    }

    fn open(&self, monitor: Option<&str>) -> Result<Box<dyn MonitorCapture>, CaptureError> {
        let capture =
            Capture::output(monitor).map_err(|e| CaptureError::Unavailable(e.to_string()))?;
        Ok(Box::new(ExtCapture { capture }))
    }
}

struct ExtCapture {
    capture: Capture,
}

impl MonitorCapture for ExtCapture {
    fn next(&mut self, timeout: Duration) -> Result<Option<Frame>, CaptureError> {
        let changed = self
            .capture
            .poll(timeout)
            .map_err(|e| CaptureError::Ended(e.to_string()))?;
        if !changed {
            return Ok(None);
        }
        let Some(picture) = self.capture.picture() else {
            return Ok(None);
        };
        let mut data = Vec::with_capacity(picture.width * 4 * picture.height);
        for y in 0..picture.height {
            data.extend_from_slice(&picture.data[y * picture.stride..][..picture.width * 4]);
        }
        Ok(Some(Frame {
            width: picture.width as u32,
            height: picture.height as u32,
            stride: picture.width * 4,
            format: PixelFormat::Bgra,
            data,
        }))
    }
}
