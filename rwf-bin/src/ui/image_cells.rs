//! Shrink a [`CanonicalImage`] into terminal cells drawn as `▄`: each cell is one pixel
//! wide and two tall (upper pixel = background, lower = foreground). Pure computation
//! — called from the draw path every frame, so a resize needs no new job (7.24 §3.1 #4).

use rwf_lib::media_preview::CanonicalImage;

pub type Rgb = (u8, u8, u8);

/// Cells (`cols`, `rows`) that `img` occupies when fitted, aspect kept, into a
/// `max_cols × max_rows` area. Upscales small images to fill the area.
pub fn fit_cells(img_w: u32, img_h: u32, max_cols: u16, max_rows: u16) -> (u16, u16) {
    if img_w == 0 || img_h == 0 || max_cols == 0 || max_rows == 0 {
        return (0, 0);
    }
    let scale =
        (f64::from(max_cols) / f64::from(img_w)).min(f64::from(max_rows) * 2.0 / f64::from(img_h));
    let cols = ((f64::from(img_w) * scale).round() as u16).clamp(1, max_cols);
    let px_h = ((f64::from(img_h) * scale).round() as u32).max(1);
    let rows = (px_h.div_ceil(2) as u16).clamp(1, max_rows);
    (cols, rows)
}

/// Area-average resample of `img` to `tw × th` pixels (row-major).
pub fn resample(img: &CanonicalImage, tw: u32, th: u32) -> Vec<Rgb> {
    let mut out = Vec::with_capacity((tw as usize) * (th as usize));
    for ty in 0..th {
        let y0 = ty * img.height / th;
        let y1 = ((ty + 1) * img.height / th).max(y0 + 1).min(img.height);
        for tx in 0..tw {
            let x0 = tx * img.width / tw;
            let x1 = ((tx + 1) * img.width / tw).max(x0 + 1).min(img.width);
            let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
            for y in y0..y1 {
                for x in x0..x1 {
                    let p = img.pixel(x, y);
                    r += u32::from(p.0);
                    g += u32::from(p.1);
                    b += u32::from(p.2);
                    n += 1;
                }
            }
            let n = n.max(1);
            out.push(((r / n) as u8, (g / n) as u8, (b / n) as u8));
        }
    }
    out
}

/// Cells of `img` fitted into `max_cols × max_rows`: `(cols, rows, cells)` where
/// `cells[row * cols + col] = (upper, lower)`.
pub fn to_cells(img: &CanonicalImage, max_cols: u16, max_rows: u16) -> (u16, u16, Vec<(Rgb, Rgb)>) {
    let (cols, rows) = fit_cells(img.width, img.height, max_cols, max_rows);
    if cols == 0 || rows == 0 {
        return (0, 0, Vec::new());
    }
    let (w, h) = (u32::from(cols), u32::from(rows) * 2);
    let px = resample(img, w, h);
    let mut cells = Vec::with_capacity(usize::from(cols) * usize::from(rows));
    for row in 0..h / 2 {
        for col in 0..w {
            let upper = px[((row * 2) * w + col) as usize];
            let lower = px[((row * 2 + 1) * w + col) as usize];
            cells.push((upper, lower));
        }
    }
    (cols, rows, cells)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, c: Rgb) -> CanonicalImage {
        let mut v = Vec::new();
        for _ in 0..w * h {
            v.extend_from_slice(&[c.0, c.1, c.2]);
        }
        CanonicalImage::new(w, h, v).unwrap()
    }

    #[test]
    fn fit_keeps_aspect_with_two_pixels_per_cell() {
        // 640×360 into 80×40 cells (80×80 px box): width-bound → 80 cols, 45 px → 23 rows.
        assert_eq!(fit_cells(640, 360, 80, 40), (80, 23));
        // Tall image is height-bound: 100×400 into 80×40 (80×80 px) → 20 cols, 40 rows.
        assert_eq!(fit_cells(100, 400, 80, 40), (20, 40));
        assert_eq!(fit_cells(10, 10, 0, 5), (0, 0));
    }

    #[test]
    fn resample_averages_blocks() {
        // 2×1: black | white → 1×1 = mid grey.
        let img = CanonicalImage::new(2, 1, vec![0, 0, 0, 255, 255, 255]).unwrap();
        assert_eq!(resample(&img, 1, 1), vec![(127, 127, 127)]);
    }

    #[test]
    fn to_cells_pairs_upper_and_lower_pixels() {
        // 1×2: red over blue → one cell (upper red, lower blue).
        let img = CanonicalImage::new(1, 2, vec![255, 0, 0, 0, 0, 255]).unwrap();
        let (cols, rows, cells) = to_cells(&img, 1, 1);
        assert_eq!((cols, rows), (1, 1));
        assert_eq!(cells, vec![((255, 0, 0), (0, 0, 255))]);
    }

    #[test]
    fn to_cells_length_matches_cols_times_rows() {
        let (c, r, cells) = to_cells(&solid(640, 360, (1, 2, 3)), 57, 19);
        assert_eq!(cells.len(), usize::from(c) * usize::from(r));
        assert!(cells.iter().all(|&(u, l)| u == (1, 2, 3) && l == (1, 2, 3)));
    }
}
