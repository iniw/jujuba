//! Draws the pulse of what a reload changed over a row that is drawn already: each cell's background turns the pulse's
//! colour and fades back to its own, so that a selected row, an added line, a changed word or a match of the search
//! each fades into its own background.

use ratatui::{buffer::Buffer, layout::Rect, style::Color};

/// Blends a pulse into the background of each cell of `area`, `progress` of the way through its fade from 0 to 1, in
/// 24-bit colours if `truecolor`, and else in the colour of the palette of 256 colours nearest to the blend.
pub(super) fn draw(buffer: &mut Buffer, area: Rect, progress: f32, truecolor: bool) {
    for position in area.positions() {
        if let Some(cell) = buffer.cell_mut(position) {
            cell.bg = blend(cell.bg, progress, truecolor);
        }
    }
}

/// The colour of a pulse that fades from its colour into `background`, `progress` of the way from 0 to 1. Of 256
/// colours, the background itself is the last step, once it is the palette's nearest colour to the blend.
fn blend(background: Color, progress: f32, truecolor: bool) -> Color {
    let own = rgb(background);
    let channel = |index: usize| {
        let (from, to) = (f32::from(PULSE[index]), f32::from(own[index]));
        // A blend of two channels stays within 0 to 255, so the cast keeps it.
        (from + (to - from) * progress.clamp(0.0, 1.0)).round() as u8
    };
    let blended = [channel(0), channel(1), channel(2)];
    if truecolor {
        return Color::Rgb(blended[0], blended[1], blended[2]);
    }

    let nearest = nearest_indexed(blended);

    if nearest == nearest_indexed(own) {
        background
    } else {
        Color::Indexed(nearest)
    }
}

/// The red, green and blue of `color`, with the default background as black, and the 16 named colours as xterm draws
/// them.
fn rgb(color: Color) -> [u8; 3] {
    const NAMED: [[u8; 3]; 16] = [
        [0, 0, 0],
        [205, 0, 0],
        [0, 205, 0],
        [205, 205, 0],
        [0, 0, 238],
        [205, 0, 205],
        [0, 205, 205],
        [229, 229, 229],
        [127, 127, 127],
        [255, 0, 0],
        [0, 255, 0],
        [255, 255, 0],
        [92, 92, 255],
        [255, 0, 255],
        [0, 255, 255],
        [255, 255, 255],
    ];

    let index = match color {
        Color::Rgb(red, green, blue) => return [red, green, blue],
        Color::Reset | Color::Black => 0,
        Color::Red => 1,
        Color::Green => 2,
        Color::Yellow => 3,
        Color::Blue => 4,
        Color::Magenta => 5,
        Color::Cyan => 6,
        Color::Gray => 7,
        Color::DarkGray => 8,
        Color::LightRed => 9,
        Color::LightGreen => 10,
        Color::LightYellow => 11,
        Color::LightBlue => 12,
        Color::LightMagenta => 13,
        Color::LightCyan => 14,
        Color::White => 15,
        Color::Indexed(index) => index,
    };

    match index {
        0..16 => NAMED[usize::from(index)],
        16..232 => {
            let cube = index - 16;

            [cube / 36, cube / 6 % 6, cube % 6].map(|level| CUBE[usize::from(level)])
        }
        _ => [8 + 10 * (index - 232); 3],
    }
}

/// The colour of the palette of 256 colours, from the colour 16 on, that is nearest to `rgb`: of the colour cube or of
/// the grays.
fn nearest_indexed(rgb: [u8; 3]) -> u8 {
    let distance = |other: [u8; 3]| {
        (0..3)
            .map(|channel| (i32::from(rgb[channel]) - i32::from(other[channel])).pow(2))
            .sum::<i32>()
    };
    let level = |channel: u8| {
        (0..CUBE.len())
            .min_by_key(|&level| CUBE[level].abs_diff(channel))
            .expect("the cube has levels")
    };
    let [red, green, blue] = rgb.map(level);
    // The levels are below 6.
    let cube = 16 + 36 * red as u8 + 6 * green as u8 + blue as u8;
    let average = rgb.iter().map(|&channel| u16::from(channel)).sum::<u16>() / 3;
    let gray = 232 + (average.saturating_sub(3) / 10).min(23) as u8;

    [cube, gray]
        .into_iter()
        .min_by_key(|&index| distance(self::rgb(Color::Indexed(index))))
        .expect("there are two candidates")
}

/// The colour of a pulse at its start.
const PULSE: [u8; 3] = [150, 120, 30];

/// The levels of each channel of the colour cube of a palette of 256 colours, from the colour 16 on.
const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];
