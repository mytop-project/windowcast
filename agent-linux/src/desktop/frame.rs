//! One captured picture as a backend delivers it, and its conversion to the
//! tightly packed BGRA the encoder takes.

use windowcast_host::Picture;

/// Byte order of a 32-bit pixel in memory. The `x` formats carry no alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Bgrx,
    Bgra,
    Rgbx,
    Rgba,
}

/// A picture with its own row stride and pixel order (PipeWire buffers pad
/// rows and may be RGB-ordered).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// Bytes from the start of one row to the next.
    pub stride: usize,
    pub format: PixelFormat,
    pub data: Vec<u8>,
}

impl Frame {
    /// Checks the sizes agree before any pixel is read.
    pub fn validate(&self) -> Result<(), String> {
        if self.width == 0 || self.height == 0 {
            return Err("the picture is empty".into());
        }
        let row = self.width as usize * 4;
        if self.stride < row {
            return Err(format!(
                "stride {} is shorter than a row of {} bytes",
                self.stride, row
            ));
        }
        let needed = self.stride * (self.height as usize - 1) + row;
        if self.data.len() < needed {
            return Err(format!(
                "{} bytes of pixels, {} needed for {}x{}",
                self.data.len(),
                needed,
                self.width,
                self.height
            ));
        }
        Ok(())
    }

    /// The picture as tightly packed BGRA with every pixel opaque: a desktop
    /// capture has no transparency, and a source that leaves its `x` byte or
    /// alpha byte unset must not make the picture see-through.
    pub fn to_picture(&self) -> Result<Picture, String> {
        self.validate()?;
        let row = self.width as usize * 4;
        let swap = matches!(self.format, PixelFormat::Rgbx | PixelFormat::Rgba);
        let mut data = Vec::with_capacity(row * self.height as usize);
        for y in 0..self.height as usize {
            let line = &self.data[y * self.stride..][..row];
            for pixel in line.chunks_exact(4) {
                if swap {
                    data.extend_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
                } else {
                    data.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
                }
            }
        }
        Ok(Picture {
            width: self.width,
            height: self.height,
            stride: row,
            data,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(format: PixelFormat, stride: usize, data: Vec<u8>) -> Frame {
        Frame {
            width: 2,
            height: 2,
            stride,
            format,
            data,
        }
    }

    #[test]
    fn padded_rows_are_packed() {
        let f = frame(
            PixelFormat::Bgra,
            12,
            vec![
                1, 2, 3, 0, 4, 5, 6, 0, 9, 9, 9, 9, //
                7, 8, 9, 0, 10, 11, 12, 0,
            ],
        );
        let p = f.to_picture().unwrap();
        assert_eq!(p.stride, 8);
        assert_eq!(
            p.data,
            vec![1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255]
        );
    }

    #[test]
    fn rgb_order_is_swapped_to_bgr() {
        let f = frame(PixelFormat::Rgbx, 8, vec![1, 2, 3, 0, 4, 5, 6, 0, 7, 8, 9, 0, 1, 1, 1, 0]);
        let p = f.to_picture().unwrap();
        assert_eq!(&p.data[..8], &[3, 2, 1, 255, 6, 5, 4, 255]);
    }

    #[test]
    fn unset_alpha_is_made_opaque() {
        let f = frame(PixelFormat::Bgrx, 8, vec![0; 16]);
        let p = f.to_picture().unwrap();
        assert!(p.data.chunks_exact(4).all(|px| px[3] == 255));
    }

    #[test]
    fn short_data_and_stride_are_refused() {
        assert!(frame(PixelFormat::Bgra, 8, vec![0; 15]).to_picture().is_err());
        assert!(frame(PixelFormat::Bgra, 4, vec![0; 16]).to_picture().is_err());
        let mut empty = frame(PixelFormat::Bgra, 8, vec![0; 16]);
        empty.width = 0;
        assert!(empty.to_picture().is_err());
    }

    #[test]
    fn the_last_row_needs_no_padding() {
        // stride 12, two rows: 12 + 8 bytes are enough.
        let f = frame(PixelFormat::Bgra, 12, vec![0; 20]);
        assert!(f.to_picture().is_ok());
    }
}
