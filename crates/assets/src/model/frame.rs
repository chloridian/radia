use std::f32::consts::TAU;

use glam::Vec3;

const NORMAL_RANGE: i32 = 1023;
const NORMAL_SCALE: f32 = 1023.0;
const NORMAL_FIELD_BITS: u32 = 11;
const NORMAL_FIELD_MASK: u32 = (1 << NORMAL_FIELD_BITS) - 1;
const INVALID_NORMAL_FIELD: u32 = NORMAL_FIELD_MASK;
const ANGLE_SHIFT: u32 = 2 * NORMAL_FIELD_BITS;
const ANGLE_STEPS: i32 = 512;
const HANDEDNESS_BIT: u32 = 1 << 31;
const MIN_NORMAL_LENGTH: f32 = 1e-6;
const MIN_TANGENT_LENGTH: f32 = 1e-6;
const MIN_PROJECTED_LENGTH: f32 = 1e-3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TangentFrame(u32);

impl TangentFrame {
    #[must_use]
    pub fn encode(normal: [f32; 3], tangent: [f32; 4]) -> Option<Self> {
        let normal = Vec3::from_array(normal);
        let length = normal.length();
        if length < MIN_NORMAL_LENGTH {
            return None;
        }
        let (qx, qy) = encode_normal(normal / length);
        let decoded = decode_normal(qx, qy);
        let [tx, ty, tz, w] = tangent;
        let angle = angle_code(Vec3::new(tx, ty, tz), decoded, qx, qy);
        let handedness = if w < 0.0 { HANDEDNESS_BIT } else { 0 };
        Some(Self(
            normal_field(qx)
                | normal_field(qy) << NORMAL_FIELD_BITS
                | angle << ANGLE_SHIFT
                | handedness,
        ))
    }

    pub(crate) fn from_bits(bits: u32) -> Option<Self> {
        let x = bits & NORMAL_FIELD_MASK;
        let y = bits >> NORMAL_FIELD_BITS & NORMAL_FIELD_MASK;
        (x != INVALID_NORMAL_FIELD && y != INVALID_NORMAL_FIELD).then_some(Self(bits))
    }

    #[must_use]
    pub fn bits(self) -> u32 {
        self.0
    }
}

fn encode_normal(normal: Vec3) -> (i32, i32) {
    let l1 = normal.x.abs() + normal.y.abs() + normal.z.abs();
    let (mut px, mut py) = (normal.x / l1, normal.y / l1);
    if normal.z < 0.0 {
        (px, py) = ((1.0 - py.abs()) * sign(px), (1.0 - px.abs()) * sign(py));
    }
    let (sx, sy) = (px * NORMAL_SCALE, py * NORMAL_SCALE);
    let candidates = [
        (sx.floor(), sy.floor()),
        (sx.floor(), sy.ceil()),
        (sx.ceil(), sy.floor()),
        (sx.ceil(), sy.ceil()),
    ];
    let mut best = (0, 0);
    let mut best_dot = f32::NEG_INFINITY;
    for (cx, cy) in candidates {
        let (qx, qy) = (quantize(cx), quantize(cy));
        let dot = decode_normal(qx, qy).dot(normal);
        if dot > best_dot {
            best = (qx, qy);
            best_dot = dot;
        }
    }
    best
}

fn quantize(scaled: f32) -> i32 {
    scaled.clamp(-NORMAL_SCALE, NORMAL_SCALE) as i32
}

fn sign(value: f32) -> f32 {
    if value >= 0.0 { 1.0 } else { -1.0 }
}

fn normal_field(code: i32) -> u32 {
    code.saturating_add(NORMAL_RANGE).clamp(0, 2 * NORMAL_RANGE).unsigned_abs()
}

fn decode_normal(qx: i32, qy: i32) -> Vec3 {
    let (mut fx, mut fy) = (qx as f32 / NORMAL_SCALE, qy as f32 / NORMAL_SCALE);
    let nz = 1.0 - fx.abs() - fy.abs();
    let fold = (-nz).max(0.0);
    fx += if fx >= 0.0 { -fold } else { fold };
    fy += if fy >= 0.0 { -fold } else { fold };
    Vec3::new(fx, fy, nz).normalize()
}

fn basis(normal: Vec3, qx: i32, qy: i32) -> (Vec3, Vec3) {
    let upper = qx.unsigned_abs().saturating_add(qy.unsigned_abs()) <= NORMAL_RANGE.unsigned_abs();
    let s = if upper { 1.0 } else { -1.0 };
    let a = -1.0 / (s + normal.z);
    let b = normal.x * normal.y * a;
    let b1 = Vec3::new(1.0 + s * normal.x * normal.x * a, s * b, -s * normal.x);
    let b2 = Vec3::new(b, s + normal.y * normal.y * a, -normal.y);
    (b1, b2)
}

fn angle_code(tangent: Vec3, normal: Vec3, qx: i32, qy: i32) -> u32 {
    let length = tangent.length();
    if length < MIN_TANGENT_LENGTH {
        return 0;
    }
    let tangent = tangent / length;
    let projected = tangent - normal * normal.dot(tangent);
    if projected.length() < MIN_PROJECTED_LENGTH {
        return 0;
    }
    let (b1, b2) = basis(normal, qx, qy);
    let angle = projected.dot(b2).atan2(projected.dot(b1));
    let code = (angle * ANGLE_STEPS as f32 / TAU).round() as i32;
    code.rem_euclid(ANGLE_STEPS).unsigned_abs()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Decoded {
        normal: Vec3,
        tangent: Vec3,
        negative: bool,
    }

    struct XorShift(u64);

    impl XorShift {
        fn next(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 40) as f32 / (1u64 << 24) as f32
        }

        fn unit(&mut self) -> Vec3 {
            let z = 2.0 * self.next() - 1.0;
            let phi = TAU * self.next();
            let r = (1.0 - z * z).max(0.0).sqrt();
            Vec3::new(r * phi.cos(), r * phi.sin(), z)
        }
    }

    fn decode(frame: TangentFrame) -> Decoded {
        let bits = frame.bits();
        let qx = (bits & NORMAL_FIELD_MASK) as i32 - NORMAL_RANGE;
        let qy = (bits >> NORMAL_FIELD_BITS & NORMAL_FIELD_MASK) as i32 - NORMAL_RANGE;
        let normal = decode_normal(qx, qy);
        let (b1, b2) = basis(normal, qx, qy);
        let theta = (bits >> ANGLE_SHIFT & 0x1ff) as f32 * TAU / ANGLE_STEPS as f32;
        Decoded {
            normal,
            tangent: theta.cos() * b1 + theta.sin() * b2,
            negative: bits & HANDEDNESS_BIT != 0,
        }
    }

    fn degrees(a: Vec3, b: Vec3) -> f64 {
        let [ax, ay, az] = a.to_array().map(f64::from);
        let [bx, by, bz] = b.to_array().map(f64::from);
        let cross = [ay * bz - az * by, az * bx - ax * bz, ax * by - ay * bx];
        let sine = cross.iter().map(|c| c * c).sum::<f64>().sqrt();
        sine.atan2(ax * bx + ay * by + az * bz).to_degrees()
    }

    fn orthogonal_tangent(normal: Vec3, random: &mut XorShift) -> Vec3 {
        loop {
            let candidate = random.unit();
            let projected = candidate - normal * normal.dot(candidate);
            if projected.length() > 0.1 {
                return projected.normalize();
            }
        }
    }

    const GOLDEN: [([f32; 3], [f32; 3], f32, u32); 9] = [
        ([1.0, 0.0, 0.0], [0.0, 0.0, -1.0], 1.0, 0x001f_fffe),
        ([-1.0, 0.0, 0.0], [0.0, 0.0, 1.0], -1.0, 0x801f_f800),
        ([0.0, 1.0, 0.0], [1.0, 0.0, 0.0], 1.0, 0x003f_f3ff),
        ([0.0, -1.0, 0.0], [1.0, 0.0, 0.0], -1.0, 0x8000_03ff),
        ([0.0, 0.0, 1.0], [1.0, 0.0, 0.0], 1.0, 0x001f_fbff),
        ([0.0, 0.0, 1.0], [0.0, 1.0, 0.0], -1.0, 0xa01f_fbff),
        ([0.48, 0.6, 0.64], [0.8, -0.6, 0.0], 1.0, 0x72eb_251c),
        ([0.48, 0.6, -0.64], [0.8, -0.6, 0.0], -1.0, 0x8d77_0e99),
        ([0.0, 0.0, 1.0], [0.0, 0.0, 1.0], 1.0, 0x001f_fbff),
    ];

    #[test]
    fn tangent_frame_matches_golden_bits() {
        for (normal, [x, y, z], w, bits) in GOLDEN {
            let encoded = TangentFrame::encode(normal, [x, y, z, w]).map(TangentFrame::bits);
            assert_eq!(encoded, Some(bits), "normal {normal:?}, tangent {:?}, w {w}", [x, y, z]);
        }
    }

    #[test]
    fn tangent_frame_round_trips_within_bounds() {
        let mut random = XorShift(0x9e37_79b9_7f4a_7c15);
        let mut normals = vec![
            Vec3::X,
            Vec3::NEG_X,
            Vec3::Y,
            Vec3::NEG_Y,
            Vec3::Z,
            Vec3::NEG_Z,
            Vec3::new(0.6, 0.8, 0.0),
            Vec3::new(0.6, -0.8, -0.0),
            Vec3::new(-0.8, 0.6, 0.0),
            Vec3::new(-0.8, -0.6, -0.0),
        ];
        normals.extend((0..100_000).map(|_| random.unit()));
        for (index, normal) in normals.into_iter().enumerate() {
            let tangent = orthogonal_tangent(normal, &mut random);
            let w = if index % 2 == 0 { 1.0 } else { -1.0 };
            let frame = TangentFrame::encode(normal.to_array(), tangent.extend(w).to_array())
                .expect("unit normal encodes");
            let decoded = decode(frame);
            let normal_error = degrees(normal, decoded.normal);
            let tangent_error = degrees(tangent, decoded.tangent);
            assert!(normal_error <= 0.09, "normal {normal} error {normal_error}");
            assert!(
                tangent_error <= 0.44,
                "normal {normal} tangent {tangent} error {tangent_error}"
            );
            assert_eq!(decoded.negative, w < 0.0, "normal {normal}");
        }
    }

    #[test]
    fn tangent_frame_basis_is_orthonormal_on_fold() {
        for sum in [1022, 1023, 1024, 1025] {
            for split in [1, 300, 512] {
                for (sx, sy) in [(1, 1), (1, -1), (-1, 1), (-1, -1)] {
                    let (qx, qy) = (sx * split, sy * (sum - split));
                    let normal = decode_normal(qx, qy);
                    let (b1, b2) = basis(normal, qx, qy);
                    let case = format!("qx {qx}, qy {qy}");
                    for vector in [normal, b1, b2] {
                        assert!((vector.length() - 1.0).abs() <= 1e-5, "{case}");
                    }
                    for (a, b) in [(normal, b1), (normal, b2), (b1, b2)] {
                        assert!(a.dot(b).abs() <= 1e-5, "{case}");
                    }
                    assert!(b1.cross(b2).dot(normal) > 0.9999, "{case}");
                }
            }
        }
    }

    #[test]
    fn tangent_frame_rejects_zero_normal() {
        for normal in [[0.0, 0.0, 0.0], [1e-7, 0.0, 0.0]] {
            assert_eq!(TangentFrame::encode(normal, [1.0, 0.0, 0.0, 1.0]), None);
        }
    }

    #[test]
    fn tangent_frame_rejects_invalid_bits() {
        for bits in [0x7ff, 0x7ff << 11, 0x003f_ffff, 0xffff_ffff] {
            assert_eq!(TangentFrame::from_bits(bits), None, "{bits:#x}");
        }
        for (_, _, _, bits) in GOLDEN {
            assert_eq!(TangentFrame::from_bits(bits).map(TangentFrame::bits), Some(bits));
        }
    }
}
