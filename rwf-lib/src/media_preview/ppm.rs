//! Binary PPM (`P6`, maxval 255) — the format ffmpeg's `-c:v ppm` writes.

use super::CanonicalImage;

/// Parse a single P6 image. Trailing bytes after the pixel data are ignored.
pub fn parse_p6(data: &[u8]) -> Result<CanonicalImage, String> {
    let mut pos = 0usize;
    let magic = next_token(data, &mut pos).ok_or("empty PPM")?;
    if magic != b"P6" {
        return Err("not a binary PPM (P6)".to_string());
    }
    let width = parse_u32(next_token(data, &mut pos), "width")?;
    let height = parse_u32(next_token(data, &mut pos), "height")?;
    let maxval = parse_u32(next_token(data, &mut pos), "maxval")?;
    if maxval != 255 {
        return Err(format!("unsupported PPM maxval {maxval}"));
    }
    // Exactly one whitespace byte separates maxval from the pixels.
    pos += 1;
    let need = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(3))
        .ok_or("PPM dimensions overflow")?;
    let pixels = pos
        .checked_add(need)
        .and_then(|end| data.get(pos..end))
        .ok_or("truncated PPM")?;
    CanonicalImage::new(width, height, pixels.to_vec()).ok_or_else(|| "empty PPM image".to_string())
}

fn parse_u32(token: Option<&[u8]>, what: &str) -> Result<u32, String> {
    let token = token.ok_or_else(|| format!("PPM header ends before {what}"))?;
    std::str::from_utf8(token)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("bad PPM {what}"))
}

/// Next whitespace-separated header token, skipping `#` comments.
fn next_token<'a>(data: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    loop {
        while *pos < data.len() && data[*pos].is_ascii_whitespace() {
            *pos += 1;
        }
        if *pos < data.len() && data[*pos] == b'#' {
            while *pos < data.len() && data[*pos] != b'\n' {
                *pos += 1;
            }
        } else {
            break;
        }
    }
    let start = *pos;
    while *pos < data.len() && !data[*pos].is_ascii_whitespace() {
        *pos += 1;
    }
    (start < *pos).then(|| &data[start..*pos])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ppm(header: &str, pixels: &[u8]) -> Vec<u8> {
        let mut v = header.as_bytes().to_vec();
        v.extend_from_slice(pixels);
        v
    }

    #[test]
    fn parses_ffmpeg_style_header() {
        let img = parse_p6(&ppm("P6\n2 1\n255\n", &[1, 2, 3, 4, 5, 6])).unwrap();
        assert_eq!((img.width, img.height), (2, 1));
        assert_eq!(img.pixel(1, 0), (4, 5, 6));
    }

    #[test]
    fn skips_comments_and_ignores_trailing_bytes() {
        let img = parse_p6(&ppm("P6 # made by test\n1 1 255\n", &[9, 8, 7, 0, 0])).unwrap();
        assert_eq!(img.pixel(0, 0), (9, 8, 7));
    }

    #[test]
    fn rejects_truncated_pixels() {
        let err = parse_p6(&ppm("P6\n2 2\n255\n", &[0; 11])).unwrap_err();
        assert!(err.contains("truncated"), "{err}");
    }

    #[test]
    fn rejects_other_formats_and_maxvals() {
        assert!(parse_p6(b"P3\n1 1\n255\n0 0 0").is_err());
        assert!(parse_p6(&ppm("P6\n1 1\n65535\n", &[0; 6])).is_err());
        assert!(parse_p6(b"").is_err());
        assert!(parse_p6(b"P6\n1").is_err());
    }
}
