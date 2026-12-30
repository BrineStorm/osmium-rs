// Ported from to_chars.hpp of JSON for Modern C++ 3.11.3.
//
// Copyright 2009 Florian Loitsch <https://florian.loitsch.com/>
// Copyright 2013-2023 Niels Lohmann <https://nlohmann.me>
//
// Permission is hereby granted, free of charge, to any person obtaining a
// copy of this software and associated documentation files (the "Software"),
// to deal in the Software without restriction, including without limitation
// the rights to use, copy, modify, merge, publish, distribute, sublicense,
// and/or sell copies of the Software, and to permit persons to whom the
// Software is furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in
// all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
// FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
// DEALINGS IN THE SOFTWARE.
//! Numbers in JSON files. The algorithm Grisu2 gives digits that read back as
//! the same number, but sometimes more of them than needed.

/// A number `mantissa * 2^exponent`.
#[derive(Clone, Copy)]
struct Float {
    mantissa: u64,
    exponent: i32,
}

impl Float {
    fn normalize(self) -> Self {
        let shift = self.mantissa.leading_zeros();
        Self {
            mantissa: self.mantissa << shift,
            exponent: self.exponent - shift as i32,
        }
    }

    /// The upper half of the product, rounded.
    fn multiply(self, other: Self) -> Self {
        let product = u128::from(self.mantissa) * u128::from(other.mantissa);
        Self {
            mantissa: ((product + (1 << 63)) >> 64) as u64,
            exponent: self.exponent + other.exponent + 64,
        }
    }
}

/// The number and the ends of the range that is read back as this number.
fn boundaries(value: f64) -> [Float; 3] {
    const HIDDEN: u64 = 1 << 52;
    let bits = value.to_bits();
    let (exponent, fraction) = ((bits >> 52) as i32, bits & (HIDDEN - 1));
    let float = |mantissa, exponent| Float { mantissa, exponent };
    let value = if exponent == 0 {
        float(fraction, -1074)
    } else {
        float(fraction | HIDDEN, exponent - 1075)
    };
    let upper = float(2 * value.mantissa + 1, value.exponent - 1).normalize();
    let mut lower = if fraction == 0 && exponent > 1 {
        float(4 * value.mantissa - 1, value.exponent - 2)
    } else {
        float(2 * value.mantissa - 1, value.exponent - 1)
    };
    lower.mantissa <<= lower.exponent - upper.exponent;
    lower.exponent = upper.exponent;
    [lower, value.normalize(), upper]
}

/// Returns the digits and the power of 10 for the last one.
fn digits(value: f64) -> (Vec<u8>, i32) {
    let [lower, value, upper] = boundaries(value);
    let wanted = -61 - upper.exponent;
    let power = wanted * 78913 / (1 << 18) + i32::from(wanted > 0);
    let index = (300 + power + 7) / 8;
    let (mantissa, exponent) = POWERS[index as usize];
    let scale = Float { mantissa, exponent };
    let value = value.multiply(scale).mantissa;
    let lower = lower.multiply(scale).mantissa + 1;
    let upper = upper.multiply(scale);
    let shift = -upper.exponent;
    let upper = upper.mantissa - 1;

    let mut power = 300 - 8 * index;
    let (mut range, mut distance) = (upper - lower, upper - value);
    let one = 1u64 << shift;
    let (mut whole, mut rest) = (upper >> shift, upper & (one - 1));
    let mut out = Vec::new();
    let mut unit = 1;
    let mut left = 1;
    while whole / unit >= 10 {
        unit *= 10;
        left += 1;
    }
    while left > 0 {
        out.push(b'0' + (whole / unit) as u8);
        whole %= unit;
        left -= 1;
        let rest = (whole << shift) + rest;
        if rest <= range {
            round(&mut out, distance, range, rest, unit << shift);
            return (out, power + left);
        }
        unit /= 10;
    }
    loop {
        rest *= 10;
        range *= 10;
        distance *= 10;
        out.push(b'0' + (rest >> shift) as u8);
        rest &= one - 1;
        power -= 1;
        if rest <= range {
            round(&mut out, distance, range, rest, one);
            return (out, power);
        }
    }
}

/// Moves the last digit closer to the number.
fn round(out: &mut [u8], distance: u64, range: u64, mut rest: u64, unit: u64) {
    while rest < distance
        && range - rest >= unit
        && (rest + unit < distance || distance - rest > rest + unit - distance)
    {
        if let Some(last) = out.last_mut() {
            *last -= 1;
        }
        rest += unit;
    }
}

pub fn to_text(value: f64) -> String {
    let sign = if value.is_sign_negative() { "-" } else { "" };
    if value == 0.0 {
        return format!("{sign}0.0");
    }
    let (digits, power) = digits(value.abs());
    let digits = String::from_utf8_lossy(&digits);
    let count = digits.len() as i32;
    // The place of the point.
    let point = count + power;
    if (count..=15).contains(&point) {
        let zeros = "0".repeat(power as usize);
        return format!("{sign}{digits}{zeros}.0");
    }
    if (1..=15).contains(&point) {
        let (whole, rest) = digits.split_at(point as usize);
        return format!("{sign}{whole}.{rest}");
    }
    if (-3..=0).contains(&point) {
        let zeros = "0".repeat(-point as usize);
        return format!("{sign}0.{zeros}{digits}");
    }
    let (first, rest) = digits.split_at(1);
    let separator = if rest.is_empty() { "" } else { "." };
    let exponent = point - 1;
    let direction = if exponent < 0 { '-' } else { '+' };
    let exponent = exponent.abs();
    format!("{sign}{first}{separator}{rest}e{direction}{exponent:02}")
}

/// Rounded powers of 10 from -300 to 324 in steps of 8.
const POWERS: [(u64, i32); 79] = [
    (0xab70_fe17_c79a_c6ca, -1060),
    (0xff77_b1fc_bebc_dc4f, -1034),
    (0xbe56_91ef_416b_d60c, -1007),
    (0x8dd0_1fad_907f_fc3c, -980),
    (0xd351_5c28_3155_9a83, -954),
    (0x9d71_ac8f_ada6_c9b5, -927),
    (0xea9c_2277_23ee_8bcb, -901),
    (0xaecc_4991_4078_536d, -874),
    (0x823c_1279_5db6_ce57, -847),
    (0xc210_9436_4dfb_5637, -821),
    (0x9096_ea6f_3848_984f, -794),
    (0xd774_85cb_2582_3ac7, -768),
    (0xa086_cfcd_97bf_97f4, -741),
    (0xef34_0a98_172a_ace5, -715),
    (0xb238_67fb_2a35_b28e, -688),
    (0x84c8_d4df_d2c6_3f3b, -661),
    (0xc5dd_4427_1ad3_cdba, -635),
    (0x936b_9fce_bb25_c996, -608),
    (0xdbac_6c24_7d62_a584, -582),
    (0xa3ab_6658_0d5f_daf6, -555),
    (0xf3e2_f893_dec3_f126, -529),
    (0xb5b5_ada8_aaff_80b8, -502),
    (0x8762_5f05_6c7c_4a8b, -475),
    (0xc9bc_ff60_34c1_3053, -449),
    (0x964e_858c_91ba_2655, -422),
    (0xdff9_7724_7029_7ebd, -396),
    (0xa6df_bd9f_b8e5_b88f, -369),
    (0xf8a9_5fcf_8874_7d94, -343),
    (0xb944_7093_8fa8_9bcf, -316),
    (0x8a08_f0f8_bf0f_156b, -289),
    (0xcdb0_2555_6531_31b6, -263),
    (0x993f_e2c6_d07b_7fac, -236),
    (0xe45c_10c4_2a2b_3b06, -210),
    (0xaa24_2499_6973_92d3, -183),
    (0xfd87_b5f2_8300_ca0e, -157),
    (0xbce5_0864_9211_1aeb, -130),
    (0x8cbc_cc09_6f50_88cc, -103),
    (0xd1b7_1758_e219_652c, -77),
    (0x9c40_0000_0000_0000, -50),
    (0xe8d4_a510_0000_0000, -24),
    (0xad78_ebc5_ac62_0000, 3),
    (0x813f_3978_f894_0984, 30),
    (0xc097_ce7b_c907_15b3, 56),
    (0x8f7e_32ce_7bea_5c70, 83),
    (0xd5d2_38a4_abe9_8068, 109),
    (0x9f4f_2726_179a_2245, 136),
    (0xed63_a231_d4c4_fb27, 162),
    (0xb0de_6538_8cc8_ada8, 189),
    (0x83c7_088e_1aab_65db, 216),
    (0xc45d_1df9_4271_1d9a, 242),
    (0x924d_692c_a61b_e758, 269),
    (0xda01_ee64_1a70_8dea, 295),
    (0xa26d_a399_9aef_774a, 322),
    (0xf209_787b_b47d_6b85, 348),
    (0xb454_e4a1_79dd_1877, 375),
    (0x865b_8692_5b9b_c5c2, 402),
    (0xc835_53c5_c896_5d3d, 428),
    (0x952a_b45c_fa97_a0b3, 455),
    (0xde46_9fbd_99a0_5fe3, 481),
    (0xa59b_c234_db39_8c25, 508),
    (0xf6c6_9a72_a398_9f5c, 534),
    (0xb7dc_bf53_54e9_bece, 561),
    (0x88fc_f317_f222_41e2, 588),
    (0xcc20_ce9b_d35c_78a5, 614),
    (0x9816_5af3_7b21_53df, 641),
    (0xe2a0_b5dc_971f_303a, 667),
    (0xa8d9_d153_5ce3_b396, 694),
    (0xfb9b_7cd9_a4a7_443c, 720),
    (0xbb76_4c4c_a7a4_4410, 747),
    (0x8bab_8eef_b640_9c1a, 774),
    (0xd01f_ef10_a657_842c, 800),
    (0x9b10_a4e5_e991_3129, 827),
    (0xe710_9bfb_a19c_0c9d, 853),
    (0xac28_20d9_623b_f429, 880),
    (0x8044_4b5e_7aa7_cf85, 907),
    (0xbf21_e440_03ac_dd2d, 933),
    (0x8e67_9c2f_5e44_ff8f, 960),
    (0xd433_179d_9c8c_b841, 986),
    (0x9e19_db92_b4e3_1ba9, 1013),
];

#[test]
fn numbers() {
    for (value, text) in [
        (0.0, "0.0"),
        (1.0, "1.0"),
        (120.0, "120.0"),
        (-179.123_456_7, "-179.1234567"),
        (0.000_123, "0.000123"),
        (0.000_012_3, "1.23e-05"),
        (1e-7, "1e-07"),
        (1e15, "1e+15"),
        (f64::MAX, "1.7976931348623157e+308"),
        (5e-324, "5e-324"),
        // More digits than needed.
        (45.470_379_2, "45.470379200000004"),
        (75.829_829_9, "75.82982989999999"),
        (0.000_649, "0.0006489999999999999"),
        (1e23, "9.999999999999999e+22"),
    ] {
        assert_eq!(to_text(value), text);
    }
}

#[test]
fn numbers_read_back() {
    let mut bits = 1u64;
    for _ in 0..200_000 {
        bits = bits
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let value = f64::from_bits(bits);
        if value.is_finite() {
            assert_eq!(to_text(value).parse(), Ok(value));
        }
    }
}
