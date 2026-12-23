use std::io::Cursor;

const COPY_WIDTH: f32 = 512f32;
const COPY_HEIGHT: f32 = 192f32;
const READABLE_CONTRAST: f32 = 1.5f32;
const SOLID_ALPHA: f32 = 0.5f32;
const CELLS_PER_HEIGHT: f32 = 6f32;
const OCCUPIED_CELL: f32 = 0.05f32;
const READABLE_CELL: f32 = 0.1f32;
const READABLE_AREA: f32 = 0.4f32;
const READABLE_WIDTH: f32 = 0.7f32;
const ONE_COLOUR_TOLERANCE: i32 = 24;
const ONE_COLOUR_SHARE: f32 = 0.9f32;
const FILLED_BOX: f32 = 0.9f32;
const BACKGROUND: [u8; 3] = [0x0B, 0x0B, 0x0C];
const TEXT: [u8; 3] = [0xF4, 0xF2, 0xEE];

pub(super) fn normalize(bytes: &[u8]) -> Result<Option<Vec<u8>>, ()> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_limits(png::Limits { bytes: 16 * 1024 * 1024 });
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|_| ())?;
    let (w, h) = (reader.info().width, reader.info().height);
    if w == 0 || h == 0 || w > 4096 || h > 2048 || w as u64 * h as u64 > 2_097_152 { return Err(()); }
    let mut data = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut data).map_err(|_| ())?;
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    let samples = info.color_type.samples();
    for p in data[..info.buffer_size()].chunks_exact(samples) {
        match info.color_type {
            png::ColorType::Rgba => rgba.extend_from_slice(p),
            png::ColorType::Rgb => rgba.extend_from_slice(&[p[0],p[1],p[2],255]),
            png::ColorType::Grayscale => rgba.extend_from_slice(&[p[0],p[0],p[0],255]),
            png::ColorType::GrayscaleAlpha => rgba.extend_from_slice(&[p[0],p[0],p[0],p[1]]),
            _ => return Err(()),
        }
    }
    prepare(&mut rgba, w, h);
    let mut left = w;let mut top = h;let mut right = 0;let mut bottom = 0;
    for y in 0..h { for x in 0..w {
        if rgba[((y*w+x)*4+3) as usize] > 2 { left=left.min(x);top=top.min(y);right=right.max(x+1);bottom=bottom.max(y+1); }
    } }
    if left >= right || top >= bottom { return Ok(None); }
    let (trimmed_w, trimmed_h) = (right - left, bottom - top);
    let mut trimmed = Vec::with_capacity((trimmed_w * trimmed_h * 4) as usize);
    for y in top..bottom { trimmed.extend_from_slice(&rgba[((y*w+left)*4) as usize..((y*w+right)*4) as usize]); }
    let argb = trimmed.chunks_exact(4).map(|p| ((p[3] as u32) << 24) | ((p[0] as u32) << 16) | ((p[1] as u32) << 8) | p[2] as u32).collect::<Vec<_>>();
    match logo_look(trimmed_w, trimmed_h, &argb) {
        LogoLook::AsDrawn => encode(&trimmed, trimmed_w, trimmed_h),
        LogoLook::Light => {
            for p in trimmed.chunks_exact_mut(4) { p[..3].copy_from_slice(&TEXT); }
            encode(&trimmed, trimmed_w, trimmed_h)
        }
        LogoLook::TextTitle => Ok(None),
    }
}

fn encode(rgba: &[u8], w: u32, h: u32) -> Result<Option<Vec<u8>>, ()> {
    let mut output = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut output, w, h);
        encoder.set_color(png::ColorType::Rgba);encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header().map_err(|_| ())?.write_image_data(rgba).map_err(|_| ())?;
    }
    Ok(Some(output))
}

fn prepare(rgba: &mut [u8], w: u32, h: u32) {
    let transparent = rgba.chunks_exact(4).any(|p| p[3] < 250);
    if !transparent {
        let corners = [0, w-1, (h-1)*w, w*h-1];
        let black = corners.iter().all(|i| rgba[*i as usize*4..*i as usize*4+3].iter().all(|c| *c < 16));
        let white = corners.iter().all(|i| rgba[*i as usize*4..*i as usize*4+3].iter().all(|c| *c > 239));
        if black || white { for p in rgba.chunks_exact_mut(4) {
            let maximum = *p[..3].iter().max().unwrap();let minimum = *p[..3].iter().min().unwrap();
            let alpha = if black { maximum } else { 255-minimum };
            for c in &mut p[..3] { *c = if alpha == 0 { 255 } else if black { (*c as u16*255/alpha as u16) as u8 } else { 255-((255-*c) as u16*255/alpha as u16) as u8 }; }
            p[3] = alpha;
        } }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LogoLook { AsDrawn, Light, TextTitle }

pub(super) fn logo_look(width: u32, height: u32, argb: &[u32]) -> LogoLook {
    let copy = LogoCopy::new(width, height, argb);
    if copy.visible == 0 { return LogoLook::TextTitle; }
    if copy.name_is_readable() { return LogoLook::AsDrawn; }
    if copy.is_one_colour() && (copy.visible as f32) < (copy.size as f32) * FILLED_BOX { LogoLook::Light } else { LogoLook::TextTitle }
}

struct LogoCopy {
    width: usize,
    height: usize,
    size: usize,
    colour: Vec<u32>,
    readable: Vec<bool>,
    solid_dark: Vec<bool>,
    visible: usize,
}

impl LogoCopy {
    fn new(source_width: u32, source_height: u32, argb: &[u32]) -> Self {
        let source_width = source_width as usize;
        let source_height = source_height as usize;
        let shrink = 1f32.max((source_width as f32 / COPY_WIDTH).max(source_height as f32 / COPY_HEIGHT));
        let width = ((source_width as f32 / shrink).round() as i64).max(1) as usize;
        let height = ((source_height as f32 / shrink).round() as i64).max(1) as usize;
        let size = width * height;
        let mut colour = vec![0u32; size];
        let mut readable = vec![false; size];
        let mut solid_dark = vec![false; size];
        let mut visible = 0usize;
        let mut alpha = vec![0u64; size];
        let mut red = vec![0u64; size];
        let mut green = vec![0u64; size];
        let mut blue = vec![0u64; size];
        let mut samples = vec![0u32; size];
        let column = (0..source_width).map(|x| (x as u64 * width as u64 / source_width as u64) as usize).collect::<Vec<_>>();
        for y in 0..source_height {
            let row = (y as u64 * height as u64 / source_height as u64) as usize * width;
            for x in 0..source_width {
                let at = row + column[x];
                samples[at] += 1;
                let pixel = argb[y * source_width + x];
                let a = (pixel >> 24) & 0xFF;
                if a == 0 { continue; }
                alpha[at] += a as u64;
                red[at] += a as u64 * ((pixel >> 16) & 0xFF) as u64;
                green[at] += a as u64 * ((pixel >> 8) & 0xFF) as u64;
                blue[at] += a as u64 * (pixel & 0xFF) as u64;
            }
        }
        let linear = linear_table();
        let ground_red = BACKGROUND[0] as f32 / 255f32;
        let ground_green = BACKGROUND[1] as f32 / 255f32;
        let ground_blue = BACKGROUND[2] as f32 / 255f32;
        let ground_light = 0.2126f32 * linear[BACKGROUND[0] as usize] + 0.7152f32 * linear[BACKGROUND[1] as usize] +
            0.0722f32 * linear[BACKGROUND[2] as usize] + 0.05f32;
        for at in 0..size {
            if alpha[at] == 0 { continue; }
            let denominator = 255f32 * samples[at] as f32;
            let opacity = alpha[at] as f32 / denominator;
            let over = |sum: u64, under: f32| -> f32 {
                let value = ((sum as f32 / denominator + under * 255f32 * (1f32 - opacity)).round() as i64).clamp(0, 255) as usize;
                linear[value]
            };
            let light = 0.2126f32 * over(red[at], ground_red) + 0.7152f32 * over(green[at], ground_green) +
                0.0722f32 * over(blue[at], ground_blue) + 0.05f32;
            readable[at] = light.max(ground_light) / light.min(ground_light) >= READABLE_CONTRAST;
            solid_dark[at] = !readable[at] && opacity >= SOLID_ALPHA;
            if !readable[at] && !solid_dark[at] { continue; }
            visible += 1;
            colour[at] = (((red[at] / alpha[at]) as u32) << 16) | (((green[at] / alpha[at]) as u32) << 8) | (blue[at] / alpha[at]) as u32;
        }
        Self { width, height, size, colour, readable, solid_dark, visible }
    }

    fn is_visible(&self, at: usize) -> bool { self.readable[at] || self.solid_dark[at] }

    fn name_is_readable(&self) -> bool {
        let cell = ((self.height as f32 / CELLS_PER_HEIGHT).round() as i64).max(4) as usize;
        let mut occupied = 0usize;
        let mut occupied_readable = 0usize;
        let mut columns = 0usize;
        let mut columns_readable = 0usize;
        let mut left = 0;
        while left < self.width {
            let mut column_occupied = false;
            let mut column_readable = false;
            let mut top = 0;
            while top < self.height {
                let right = (left + cell).min(self.width);
                let bottom = (top + cell).min(self.height);
                let mut seen = 0usize;
                let mut read = 0usize;
                for y in top..bottom { for x in left..right {
                    let at = y * self.width + x;
                    if self.is_visible(at) { seen += 1; }
                    if self.readable[at] { read += 1; }
                } }
                if seen == 0 || (seen as f32) < ((right - left) * (bottom - top)) as f32 * OCCUPIED_CELL { top += cell; continue; }
                column_occupied = true;
                occupied += seen;
                if (read as f32) >= seen as f32 * READABLE_CELL { column_readable = true; occupied_readable += seen; }
                top += cell;
            }
            if column_occupied { columns += 1; }
            if column_readable { columns_readable += 1; }
            left += cell;
        }
        if occupied == 0 { return self.readable.iter().any(|readable| *readable); }
        (occupied_readable as f32) >= occupied as f32 * READABLE_AREA && (columns_readable as f32) >= columns as f32 * READABLE_WIDTH
    }

    fn is_one_colour(&self) -> bool {
        let red = self.median(16);
        let green = self.median(8);
        let blue = self.median(0);
        let same = (0..self.size).filter(|at| {
            self.is_visible(*at) && (self.channel(*at, 16) as i32 - red).abs() <= ONE_COLOUR_TOLERANCE &&
                (self.channel(*at, 8) as i32 - green).abs() <= ONE_COLOUR_TOLERANCE &&
                (self.channel(*at, 0) as i32 - blue).abs() <= ONE_COLOUR_TOLERANCE
        }).count();
        (same as f32) >= self.visible as f32 * ONE_COLOUR_SHARE
    }

    fn channel(&self, at: usize, shift: u32) -> u32 { (self.colour[at] >> shift) & 0xFF }

    fn median(&self, shift: u32) -> i32 {
        let mut counts = [0usize; 256];
        for at in 0..self.size { if self.is_visible(at) { counts[self.channel(at, shift) as usize] += 1; } }
        let mut left = (self.visible / 2) as i64;
        for (value, count) in counts.iter().enumerate() {
            left -= *count as i64;
            if left < 0 { return value as i32; }
        }
        0
    }
}

fn linear_table() -> [f32; 256] {
    let mut table = [0f32; 256];
    for (index, entry) in table.iter_mut().enumerate() {
        let value = index as f32 / 255f32;
        *entry = if value <= 0.04045f32 { value / 12.92f32 } else {
            let base = ((value + 0.055f32) / 1.055f32) as f64;
            base.powf(2.4f32 as f64) as f32
        };
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: u32 = 640;
    const HEIGHT: u32 = 180;
    const WHITE: u32 = 0xFFFFFFFF;
    const BLACK: u32 = 0xFF000000;
    const DARK_GREY: u32 = 0xFF202022;
    const NAVY: u32 = 0xFF0A103C;
    const RED: u32 = 0xFFE61E1E;
    const DARK_RED: u32 = 0xFF9F0000;
    const BUGONIA: u32 = 0xFF5B0203;
    const FAINT_SHADOW: u32 = 0x50000000;

    struct Logo { pixels: Vec<u32> }

    impl Logo {
        fn new() -> Self { Self { pixels: vec![0; (WIDTH * HEIGHT) as usize] } }

        fn boxed(mut self, left: i32, top: i32, right: i32, bottom: i32, colour: u32) -> Self {
            for y in top.max(0)..bottom.min(HEIGHT as i32) {
                for x in left.max(0)..right.min(WIDTH as i32) {
                    self.pixels[(y as u32 * WIDTH + x as u32) as usize] = colour;
                }
            }
            self
        }

        fn letters(self, colour: u32, which: std::ops::RangeInclusive<i32>, grow: i32, height: i32, top: i32) -> Self {
            let mut logo = self;
            for letter in which {
                let left = 20 + letter * 100;
                logo = logo.boxed(left - grow, top - grow, left + 20 + grow, top + height + grow, colour)
                    .boxed(left + 50 - grow, top - grow, left + 70 + grow, top + height + grow, colour)
                    .boxed(left - grow, top + height / 2 - 10 - grow, left + 70 + grow, top + height / 2 + 10 + grow, colour);
            }
            logo
        }

        fn look(&self) -> LogoLook { logo_look(WIDTH, HEIGHT, &self.pixels) }

        fn rgba(&self) -> Vec<u8> {
            self.pixels.iter().flat_map(|p| [((p >> 16) & 0xFF) as u8, ((p >> 8) & 0xFF) as u8, (p & 0xFF) as u8, (p >> 24) as u8]).collect()
        }
    }

    fn encode_rgba(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header().unwrap().write_image_data(pixels).unwrap();
        png
    }

    fn decode_rgba(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
        let mut reader = png::Decoder::new(Cursor::new(bytes)).read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut pixels).unwrap();
        pixels.truncate(info.buffer_size());
        (info.width, info.height, pixels)
    }

    #[test]
    fn letters_that_stand_out_stay_as_drawn() {
        assert_eq!(Logo::new().letters(WHITE, 0..=5, 0, 120, 20).look(), LogoLook::AsDrawn, "white");
        assert_eq!(Logo::new().letters(BLACK, 0..=5, 6, 120, 20).letters(WHITE, 0..=5, 0, 120, 20).look(), LogoLook::AsDrawn, "white with a dark outline");
        assert_eq!(Logo::new().letters(WHITE, 0..=5, 4, 120, 20).letters(BLACK, 0..=5, 0, 120, 20).look(), LogoLook::AsDrawn, "black with a light outline");
        assert_eq!(Logo::new().boxed(0, 0, WIDTH as i32, HEIGHT as i32, WHITE).letters(BLACK, 0..=5, 0, 120, 20).look(), LogoLook::AsDrawn, "black on its own light box");
        assert_eq!(Logo::new().letters(DARK_RED, 0..=5, 0, 120, 20).look(), LogoLook::AsDrawn, "deep red");
        assert_eq!(Logo::new().letters(BLACK, 0..=0, 0, 120, 20).letters(WHITE, 1..=5, 0, 120, 20).look(), LogoLook::AsDrawn, "white name beside a dark emblem");
        assert_eq!(Logo::new().boxed(0, 0, WIDTH as i32, HEIGHT as i32, FAINT_SHADOW).letters(WHITE, 1..=3, 0, 120, 20).look(), LogoLook::AsDrawn, "white in a wide soft shadow");
        assert_eq!(Logo::new().letters(WHITE, 0..=5, 0, 120, 20).look(), LogoLook::AsDrawn, "Dune");
        assert_eq!(Logo::new().letters(WHITE, 0..=3, 0, 120, 20).look(), LogoLook::AsDrawn, "Seven");
        assert_eq!(Logo::new().letters(WHITE, 0..=4, 0, 120, 20).look(), LogoLook::AsDrawn, "Elf");
    }

    #[test]
    fn dark_letters_of_one_colour_turn_light() {
        assert_eq!(Logo::new().letters(BLACK, 0..=5, 0, 120, 20).look(), LogoLook::Light, "black");
        assert_eq!(Logo::new().letters(DARK_GREY, 0..=5, 0, 120, 20).look(), LogoLook::Light, "dark grey");
        assert_eq!(Logo::new().letters(NAVY, 0..=5, 0, 120, 20).look(), LogoLook::Light, "dark blue");
        assert_eq!(Logo::new().letters(BUGONIA, 0..=5, 0, 120, 20).look(), LogoLook::Light, "Bugonia");
    }

    #[test]
    fn a_name_lost_in_the_dark_falls_back_to_the_text_title() {
        assert_eq!(Logo::new().letters(NAVY, 0..=4, 0, 120, 20).letters(RED, 5..=5, 0, 120, 20).look(), LogoLook::TextTitle, "dark blue with one red letter");
        assert_eq!(Logo::new().letters(WHITE, 0..=2, 0, 120, 20).letters(BLACK, 3..=5, 0, 120, 20).look(), LogoLook::TextTitle, "half the name in black");
        assert_eq!(Logo::new().letters(BLACK, 0..=5, 0, 110, 0).letters(RED, 0..=5, 0, 20, 150).look(), LogoLook::TextTitle, "black over a red tagline");
        assert_eq!(Logo::new().boxed(0, 0, WIDTH as i32, HEIGHT as i32, DARK_GREY).look(), LogoLook::TextTitle, "a solid dark box");
        assert_eq!(Logo::new().boxed(0, 0, WIDTH as i32, HEIGHT as i32, DARK_GREY).letters(BLACK, 0..=5, 0, 120, 20).look(), LogoLook::TextTitle, "black on its own dark box");
        assert_eq!(Logo::new().look(), LogoLook::TextTitle, "nothing drawn");
    }

    #[test]
    fn dark_one_colour_wordmark_keeps_its_shape_in_the_text_colour() {
        let png = encode_rgba(5, 1, &[0,0,0,0, 0,0,0,255, 0,0,0,0, 0,0,0,255, 0,0,0,0]);
        let output = normalize(&png).unwrap().unwrap();
        let (w, h, pixels) = decode_rgba(&output);
        assert_eq!((w, h), (3, 1));
        assert_eq!(pixels, [0xF4,0xF2,0xEE,255, 0xF4,0xF2,0xEE,0, 0xF4,0xF2,0xEE,255]);
    }

    #[test]
    fn readable_logos_keep_their_pixels() {
        let logo = Logo::new().letters(WHITE, 0..=5, 0, 120, 20);
        let source = logo.rgba();
        let png = encode_rgba(WIDTH, HEIGHT, &source);
        let output = normalize(&png).unwrap().unwrap();
        let (w, h, pixels) = decode_rgba(&output);
        assert_eq!((w, h), (570, 120));
        let mut expected = Vec::new();
        for y in 20..140 {
            let at = ((y * WIDTH + 20) * 4) as usize;
            expected.extend_from_slice(&source[at..at + 570 * 4]);
        }
        assert_eq!(pixels, expected);
    }

    #[test]
    fn a_logo_that_loses_its_name_has_no_image() {
        let logo = Logo::new().letters(NAVY, 0..=4, 0, 120, 20).letters(RED, 5..=5, 0, 120, 20);
        let png = encode_rgba(WIDTH, HEIGHT, &logo.rgba());
        assert_eq!(normalize(&png).unwrap(), None);
    }

    #[test]
    fn opaque_dark_matte_is_removed_without_turning_into_a_white_rectangle() {
        let mut pixels=[0,0,0,255, 255,255,255,255, 0,0,0,255];
        prepare(&mut pixels,3,1);assert_eq!(pixels[3],0);assert_eq!(pixels[7],255);assert_eq!(pixels[11],0);
    }

    #[test]
    fn invalid_and_oversized_decodes_are_rejected() { assert!(normalize(b"not an image").is_err()); }

}
