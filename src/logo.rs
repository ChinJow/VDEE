//! The VD mark as vector shapes, traced from the logo picture (coordinates are its pixels / 2).

use crate::gfx::{Canvas, alpha, rgb};

/// One shape: SVG path, pen width (0 = filled), and a straight blend `from` -> `to`.
/// Colours are 0xAARRGGBB.
type Part = (&'static str, f32, (f32, f32), (f32, f32), &'static [(f32, u32)]);

/// Lowest first.
static PARTS: &[Part] = &[
    // Back of the ribbon, seen inside the V: left and right arm, both darker towards the front band.
    (
        "M205 305.65H257L357 552.6H385V620H330z",
        0.0,
        (0.0, 305.0),
        (0.0, 552.0),
        &[(0.0, 0xFF8EB0F2), (0.5, 0xFFA7B3F2), (1.0, 0xFFCCB3F0)],
    ),
    (
        "M356.5 620V553.8L425.9 382.4A125 125 0 0 1 541.2 305.65H575L500 400L385 620z",
        0.0,
        (0.0, 552.0),
        (0.0, 310.0),
        &[(0.0, 0xFFCCB3F0), (0.35, 0xFFBEBCEF), (0.7, 0xFFADD5EE), (1.0, 0xFFA6E6EE)],
    ),
    (
        "M205 305.65H257L357 552.6V620H330z",
        0.0,
        (329.0, 586.0),
        (352.0, 574.6),
        &[(0.0, 0x8C7F74C6), (0.4, 0x3C7F74C6), (1.0, 0x007F74C6)],
    ),
    (
        "M357 620V552.6L425.9 382.4L467 384L400 620z",
        0.0,
        (385.0, 586.0),
        (362.0, 574.6),
        &[(0.0, 0x707F74C6), (0.4, 0x307F74C6), (1.0, 0x007F74C6)],
    ),
    ("M311 540H403L384 615H330z", 0.0, (0.0, 548.0), (0.0, 604.0), &[(0.0, 0x007F74C6), (1.0, 0xA8786CC6)]),
    // The D: inner band.
    (
        "M544 387.35H631A117.15 117.15 0 0 1 631 621.65H536.8L521 660.65H631A156 156 0 0 0 631 348.65H500L485 400L500 418.4A46 46 0 0 1 544 387.35z",
        0.0,
        (0.0, 368.0),
        (0.0, 660.0),
        &[(0.0, 0xFF8AA0E5), (0.16, 0xFF8CB2EE), (0.46, 0xFFA1B5F0), (0.78, 0xFFCCB5F1), (0.88, 0xFFCFB1F2), (1.0, 0xFFBDA9EC)],
    ),
    (
        "M631 387.35H544A46 46 0 0 0 500 418.4L485 400L500 348.65H631z",
        0.0,
        (548.0, 0.0),
        (631.0, 0.0),
        &[(0.0, 0xFF8C8FE2), (1.0, 0x008C97E2)],
    ),
    (
        "M700 621.65H536.8L521 660.65H700z",
        0.0,
        (528.0, 0.0),
        (690.0, 0.0),
        &[(0.0, 0xFF767DD2), (0.35, 0xE0918FDD), (0.7, 0x80AE9FE6), (1.0, 0x00C0ACEE)],
    ),
    ("M562 351H631A153.6 153.6 0 0 1 631 658.2H530", 5.0, (0.0, 0.0), (1.0, 0.0), &[(0.0, 0x185563BE)]),
    ("M560 354H631A150.6 150.6 0 0 1 631 655.2H532", 11.0, (0.0, 0.0), (1.0, 0.0), &[(0.0, 0x145563BE)]),
    ("M558 357H631A147.6 147.6 0 0 1 631 652.2H534", 17.0, (0.0, 0.0), (1.0, 0.0), &[(0.0, 0x105563BE)]),
    // Outer band: lower half, then upper half, meeting in the same mint.
    (
        "M470 703.7H631A199 199 0 0 0 830 500H787A156 156 0 0 1 631 660.65H480z",
        0.0,
        (811.0, 504.0),
        (530.0, 683.0),
        &[(0.0, 0xFFABEEEC), (0.2, 0xFFAEDEF0), (0.48, 0xFFBACEEE), (0.74, 0xFFC4C1EF), (1.0, 0xFFD2B1F2)],
    ),
    (
        "M582 305.65H631A199 199 0 0 1 830 504.65V508H787V504.65A156 156 0 0 0 631 348.65H500z",
        0.0,
        (585.0, 320.0),
        (811.0, 504.0),
        &[(0.0, 0xFF97B2F0), (0.13, 0xFF9DC1F1), (0.42, 0xFFA3D6EE), (0.74, 0xFFA6E2EC), (1.0, 0xFFABEEEC)],
    ),
    (
        "M631 344.9A159.75 159.75 0 0 1 631 664.4",
        7.5,
        (0.0, 352.0),
        (0.0, 657.0),
        &[(0.0, 0x00FFFFFF), (0.25, 0x60FFFFFF), (0.5, 0x80FFFFFF), (0.75, 0x70FFFFFF), (1.0, 0x00FFFFFF)],
    ),
    // Shadow of the fold on the D.
    (
        "M631 305.65A84 84 0 0 0 546 387.35A46 46 0 0 0 500 418.4L485 400L500 348L582 305.65z",
        0.0,
        (0.0, 305.0),
        (0.0, 418.0),
        &[(0.0, 0x404C54B8), (1.0, 0x4C4A40B0)],
    ),
    // Stem of the D with the shadow of the arrow on it.
    (
        "M431 703.7L489 560.5L530 530L588 540A26.9 26.9 0 0 0 563.1 556.8L521 660.65L504 703.7z",
        0.0,
        (0.0, 552.0),
        (0.0, 670.0),
        &[(0.0, 0xFF7E7CD5), (0.2, 0xFF8885D9), (0.6, 0xFFB39EE6), (1.0, 0xFFD3B0F1)],
    ),
    ("M588 540A26.9 26.9 0 0 0 563.1 556.8L557.7 570A113 113 0 0 0 456 642L489 560.5L530 530z", 0.0, (0.0, 0.0), (1.0, 0.0), &[(0.0, 0x384C46B4)]),
    // Arrow: light upper half, blue lower half.
    (
        "M456 642L501.5 529.6A85 85 0 0 1 583.5 469H609.65V433L703.65 505.1H590L530 535L490 568z",
        0.0,
        (490.0, 0.0),
        (703.0, 0.0),
        &[(0.0, 0xFFCDB9EF), (0.14, 0xFFC7C3EE), (0.3, 0xFFBBCCEF), (0.56, 0xFFB4DAED), (0.78, 0xFFADEAED), (1.0, 0xFFA8F3EE)],
    ),
    (
        "M456 642L485.5 569.5A125 125 0 0 1 590 505H703.65L609.65 577V540H585A130 130 0 0 0 456 642z",
        0.0,
        (490.0, 0.0),
        (703.0, 0.0),
        &[(0.0, 0xFFCEBAF0), (0.18, 0xFFBFBDF0), (0.33, 0xFFB2BAF0), (0.52, 0xFFA5B6F0), (0.75, 0xFF90B1F3), (1.0, 0xFF82AAF8)],
    ),
    (
        "M456 642A130 130 0 0 1 585 540A97 97 0 0 0 474 597.5z",
        0.0,
        (456.0, 0.0),
        (588.0, 0.0),
        &[(0.0, 0x50FFFFFF), (0.4, 0x90FFFFFF), (1.0, 0x38FFFFFF)],
    ),
    // Front band of the V: right arm, running over into the D.
    (
        "M330 655L324 686.7A40.85 40.85 0 0 0 394.9 678L513.8 384A125 125 0 0 1 630 305.65H580.5A125 125 0 0 0 464.3 384L384.2 586.7A29.3 29.3 0 0 1 357 605z",
        0.0,
        (0.0, 310.0),
        (0.0, 700.0),
        &[(0.0, 0xFFA9ECED), (0.12, 0xFFABEFEE), (0.3, 0xFFA4DFF0), (0.5, 0xFF9BCEEF), (0.72, 0xFF91BBF1), (0.92, 0xFF88ACF7)],
    ),
    (
        "M630 305.65A125 125 0 0 0 513.8 384L425 603.5L417.5 602.2L505.8 384A125 125 0 0 1 622 305.65z",
        0.0,
        (0.0, 306.0),
        (0.0, 600.0),
        &[(0.0, 0x8CFFFFFF), (0.2, 0xA0FFFFFF), (0.5, 0x60FFFFFF), (1.0, 0x00FFFFFF)],
    ),
    // Left arm, lying on top at the point.
    (
        "M168.35 305.65H216L329.8 586.7A29.3 29.3 0 0 0 384.2 586.7L391 589L355 666.7C346 686 333 691.5 320.5 681.5z",
        0.0,
        (0.0, 315.0),
        (0.0, 682.0),
        &[(0.0, 0xFF8AAFF6), (0.22, 0xFF91B4F4), (0.44, 0xFF9BC6F0), (0.66, 0xFFA1D3ED), (0.87, 0xFFA7E6EC), (1.0, 0xFFAAEFEE)],
    ),
    (
        "M212.6 306.5L326.3 588.1A33 33 0 0 0 387.7 588.1L468 386.6",
        7.4,
        (0.0, 370.0),
        (0.0, 608.0),
        &[(0.0, 0x00FFFFFF), (0.45, 0x50FFFFFF), (1.0, 0x98FFFFFF)],
    ),
];

/// Draws the mark `size` wide, centred at `x, y`, with nothing behind it.
pub fn draw(c: &Canvas, x: f32, y: f32, size: f32) {
    let k = size / 662.0;
    c.shifted(x - 499.2 * k, y - 504.65 * k, k, || {
        for &(path, pen, from, to, stops) in PARTS {
            let mut s = [(0.0, rgb(0)); 8];
            for (s, &(at, argb)) in s.iter_mut().zip(stops) {
                *s = (at, alpha(rgb(argb), (argb >> 24) as f32 / 255.0));
            }
            let (Ok(shape), Ok(brush)) = (c.gfx.shape(path), c.blend(from, to, &s[..stops.len()])) else { continue };
            unsafe {
                if pen > 0.0 {
                    c.rt.DrawGeometry(&shape, &brush, pen, None);
                } else {
                    c.rt.FillGeometry(&shape, &brush, None);
                }
            }
        }
    });
}
