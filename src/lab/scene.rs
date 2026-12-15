//! Small orthographic software renderer, shared by the cover and OBJ viewer.
use anyhow::{Context, Result, ensure};
use slint::{Image, Rgb8Pixel, SharedPixelBuffer};
use std::path::Path;

type P = [f32; 3];
type Color = [u8; 3];
#[derive(Default)]
pub struct Scene(Vec<([P; 3], Color)>);
impl Scene {
    fn quad(&mut self, a: P, b: P, c: P, d: P, color: Color) {
        self.0.push(([a, b, c], color));
        self.0.push(([a, c, d], color));
    }
    fn block(&mut self, [x, y, z]: P, [w, h, d]: P, c: Color) {
        let (l, r, b, t, n, f) = (x - w / 2., x + w / 2., y, y + h, z - d / 2., z + d / 2.);
        self.quad([l, t, n], [r, t, n], [r, t, f], [l, t, f], c);
        for z in [n, f] {
            self.quad([l, t, z], [r, t, z], [r, b, z], [l, b, z], c);
        }
        for x in [l, r] {
            self.quad([x, t, n], [x, t, f], [x, b, f], [x, b, n], c);
        }
    }
    pub fn city(city: i32, time: f32) -> Self {
        let mut s = Self::default();
        let walls = [[60, 140, 156], [180, 108, 74], [103, 91, 166]][city.clamp(0, 2) as usize];
        s.block([0., -0.5, 0.], [37., 0.5, 37.], [35, 51, 67]);
        for i in -3i32..=3 {
            for j in -3i32..=3 {
                let (x, z) = ((i * 5) as f32, (j * 5) as f32);
                let seed = ((i * 73 + j * 43 + city * 79).abs() * 59) % 97;
                if i + j > 4 || (city == 1 && i == 2) {
                    continue;
                }
                s.block([x, 0., z], [4.1, 0.14, 4.1], [69, 100, 100]);
                if seed % 5 == 0 {
                    s.block([x, 0.15, z], [3.6, 0.12, 3.6], [52, 152, 107]);
                    for k in [-1., 1.] {
                        s.block([x + k, 0.25, z], [0.9, 1.1, 0.9], [51, 117, 89]);
                    }
                    continue;
                }
                let floors = 1 + seed % (3 + city * 2);
                let h = 1.2 * floors as f32;
                s.block([x, 0.14, z], [3., h, 3.], walls);
                s.block([x, h + 0.14, z], [3.15, 0.18, 3.15], [189, 202, 189]);
                for k in 0..floors {
                    let light = if (seed + k) % 3 == 0 {
                        [255, 202, 117]
                    } else {
                        [32, 61, 80]
                    };
                    s.block([x, 0.61 + 1.2 * k as f32, z], [3.05, 0.42, 3.05], light);
                }
            }
            let v = (time * 2. + i as f32 * 7.).rem_euclid(34.) - 17.;
            s.block(
                [v, 0.02, i as f32 * 5. + 2.5],
                [0.85, 0.38, 0.43],
                [255, 175, 103],
            );
        }
        s
    }
    pub fn car(kind: i32, paint: Color) -> Self {
        let mut s = Self::default();
        let glass = [44, 79, 101];
        s.block([0., -0.2, 0.], [6., 0.2, 4.], [46, 62, 82]);
        s.block([0., 0.3, 0.], [4.5, 0.49, 1.82], paint);
        s.block([0., 0.24, 0.], [4.56, 0.13, 1.78], [26, 38, 48]);
        let h = if kind == 1 { 1.66 } else { 1.32 };
        let rear = if kind == 1 {
            -2.12
        } else if kind == 2 {
            -0.42
        } else {
            -1.63
        };
        let roof = rear + if kind == 0 { 0.53 } else { 0.12 };
        for z in [-0.86, 0.86] {
            s.quad(
                [rear, 0.79, z],
                [roof, h, z],
                [0.55, h, z],
                [1.23, 0.79, z],
                glass,
            );
            s.block([0., 0.8, z], [0.1, h - 0.8, 0.04], paint);
        }
        s.quad(
            [0.55, h, -0.86],
            [0.55, h, 0.86],
            [1.23, 0.79, 0.86],
            [1.23, 0.79, -0.86],
            glass,
        );
        s.quad(
            [roof, h, -0.86],
            [roof, h, 0.86],
            [rear, 0.79, 0.86],
            [rear, 0.79, -0.86],
            glass,
        );
        s.block([(roof + 0.55) / 2., h, 0.], [0.6 - roof, 0.07, 1.77], paint);
        for x in [-1.45, 1.45] {
            for sign in [-1., 1.] {
                for (rad, depth, col) in [
                    (0.38, 0.96, [20, 27, 34]),
                    (0.22, 0.98, [164, 182, 196]),
                    (0.1, 0.99, [45, 55, 63]),
                ] {
                    let point = |i: i32, z: f32| {
                        let a = i as f32 * std::f32::consts::TAU / 20.;
                        [x + rad * a.cos(), 0.38 + rad * a.sin(), sign * z]
                    };
                    for i in 0..20 {
                        s.0.push((
                            [
                                [x, 0.38, sign * depth],
                                point(i, depth),
                                point(i + 1, depth),
                            ],
                            col,
                        ));
                        if rad > 0.3 {
                            s.quad(
                                point(i, depth),
                                point(i + 1, depth),
                                point(i + 1, 0.67),
                                point(i, 0.67),
                                col,
                            );
                        }
                    }
                }
            }
        }
        for z in [-0.62, 0.62] {
            s.block([2.26, 0.57, z], [0.05, 0.13, 0.44], [255, 243, 189]);
            s.block([-2.26, 0.57, z], [0.05, 0.13, 0.44], [255, 65, 44]);
        }
        s
    }
    pub fn obj(path: &Path) -> Result<Self> {
        use std::io::Read;
        let f = std::fs::File::open(path)?;
        ensure!(
            f.metadata()?.is_file() && f.metadata()?.len() <= 8_000_000,
            "OBJ acima de 8 MB"
        );
        let mut text = String::new();
        f.take(8_000_001).read_to_string(&mut text)?;
        let mut points = Vec::<P>::new();
        let mut scene = Self::default();
        let mut min = [f32::MAX; 3];
        let mut max = [f32::MIN; 3];
        for line in text.lines() {
            let mut fields = line.split_whitespace();
            match fields.next() {
                Some("v") => {
                    let mut p = [0.; 3];
                    for k in 0..3 {
                        let v = fields
                            .next()
                            .context("vértice incompleto")?
                            .parse::<f32>()?;
                        ensure!(v.abs() < 1e7, "coordenada inválida");
                        min[k] = min[k].min(v);
                        max[k] = max[k].max(v);
                        p[k] = v;
                    }
                    points.push(p);
                }
                Some("f") => {
                    let face = fields
                        .take(65)
                        .map(|v| {
                            let i = v.split('/').next()?.parse::<usize>().ok()?.checked_sub(1)?;
                            points.get(i).copied()
                        })
                        .collect::<Option<Vec<_>>>()
                        .context("índice OBJ inválido")?;
                    ensure!((3..=64).contains(&face.len()), "face inválida");
                    for i in 2..face.len() {
                        scene
                            .0
                            .push(([face[0], face[i - 1], face[i]], [127, 199, 194]));
                    }
                    ensure!(scene.0.len() <= 60000, "limite de 60 mil triângulos");
                }
                _ => {}
            }
        }
        let span = (0..3).map(|k| max[k] - min[k]).fold(0., f32::max);
        ensure!(
            !scene.0.is_empty() && span > 0.00001,
            "modelo sem geometria"
        );
        for (tri, _) in &mut scene.0 {
            for p in tri {
                for k in 0..3 {
                    p[k] = (p[k] - (max[k] + min[k]) * 0.5) * 4.5 / span;
                }
                p[1] += 0.8;
            }
        }
        Ok(scene)
    }
    pub fn render(
        &self,
        angle: f32,
        pitch: f32,
        scale: f32,
        center: f32,
        w: usize,
        h: usize,
    ) -> Image {
        let mut pixels = SharedPixelBuffer::<Rgb8Pixel>::new(w as _, h as _);
        let rgb = pixels.make_mut_bytes();
        for (y, row) in rgb.chunks_exact_mut(w * 3).enumerate() {
            let t = y as f32 / h as f32;
            for px in row.chunks_exact_mut(3) {
                px.copy_from_slice(&[
                    12 + (t * 16.) as u8,
                    35 + (t * 64.) as u8,
                    55 + (t * 78.) as u8,
                ]);
            }
        }
        let mut depth = vec![f32::NEG_INFINITY; w * h];
        let (sa, ca) = angle.sin_cos();
        let (sp, cp) = pitch.sin_cos();
        let project = |[x, y, z]: P| {
            let z1 = x * sa + z * ca;
            [
                (w as f32) * 0.5 + (x * ca - z * sa) * scale,
                (h as f32) * 0.5 + ((center - y) * cp + z1 * sp) * scale,
                z1 * cp + (y - center) * sp,
            ]
        };
        for (tri, color) in &self.0 {
            let [a, b, c] = tri.map(project);
            let edge = |p: P, q: P, x: f32, y: f32| {
                (q[0] - p[0]) * (y - p[1]) - (q[1] - p[1]) * (x - p[0])
            };
            let area = edge(a, b, c[0], c[1]);
            if area.abs() < 0.01 {
                continue;
            }
            let shade = 0.58
                + 0.42
                    * (area.abs()
                        / (area.abs() + scale * ((a[2] - b[2]).abs() + (c[2] - b[2]).abs())));
            let col = color.map(|v| (v as f32 * shade) as u8);
            let range = |k: usize, max: usize| {
                (a[k].min(b[k]).min(c[k]) as usize)
                    ..(a[k].max(b[k]).max(c[k]).ceil() as usize).min(max)
            };
            for y in range(1, h) {
                for x in range(0, w) {
                    let u = edge(b, c, x as f32, y as f32) / area;
                    let v = edge(c, a, x as f32, y as f32) / area;
                    if u < 0. || v < 0. || u + v > 1. {
                        continue;
                    }
                    let z = u * a[2] + v * b[2] + (1. - u - v) * c[2];
                    let idx = y * w + x;
                    if z > depth[idx] {
                        depth[idx] = z;
                        rgb[idx * 3..idx * 3 + 3].copy_from_slice(&col);
                    }
                }
            }
        }
        Image::from_rgb8(pixels)
    }
}
