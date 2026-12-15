//! Small orthographic software renderer, shared by the cover and OBJ viewer.
use anyhow::{Context, Result, ensure};
use slint::{Image, Rgb8Pixel, SharedPixelBuffer};
use std::path::Path;

type P = [f32; 3];
type Color = [u8; 3];
#[derive(Clone, Default)]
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
        Self::read_obj(path, None, None)
    }
    pub fn read_obj(path: &Path, region: Option<usize>, paint: Option<Color>) -> Result<Self> {
        use std::io::Read;
        let f = std::fs::File::open(path)?;
        ensure!(
            f.metadata()?.is_file() && f.metadata()?.len() <= 8_000_000,
            "OBJ acima de 8 MB"
        );
        let mut text = String::new();
        f.take(8_000_001).read_to_string(&mut text)?;
        let mut colors = std::collections::HashMap::new();
        let mtl = path.with_extension("mtl");
        if let Ok(meta) = std::fs::symlink_metadata(&mtl)
            && meta.is_file()
            && meta.len() <= 256 * 1024
        {
            let mut materials = String::new();
            std::fs::File::open(mtl)?
                .take(256 * 1024)
                .read_to_string(&mut materials)?;
            let mut name = "";
            for line in materials.lines() {
                let mut fields = line.split_whitespace();
                match fields.next() {
                    Some("newmtl") => name = fields.next().unwrap_or_default(),
                    Some("Kd") => {
                        let rgb: Vec<_> = fields
                            .take(3)
                            .filter_map(|v| v.parse::<f32>().ok())
                            .map(|v| (v.clamp(0., 1.) * 255.).round() as u8)
                            .collect();
                        if let Ok(rgb) = <[u8; 3]>::try_from(rgb) {
                            colors.insert(name.to_owned(), rgb);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut color = [127, 199, 194];
        let mut points = Vec::<P>::new();
        let mut scene = Self::default();
        let mut min = [f32::MAX; 3];
        let mut max = [f32::MIN; 3];
        for line in text.lines() {
            let mut fields = line
                .split('#')
                .next()
                .unwrap_or_default()
                .split_whitespace();
            match fields.next() {
                Some("usemtl") => {
                    let name = fields.next().unwrap_or_default();
                    color = if name.eq_ignore_ascii_case("body") {
                        paint
                    } else {
                        None
                    }
                    .or_else(|| colors.get(name).copied())
                    .unwrap_or([127, 199, 194]);
                }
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
                            let index = v.split('/').next()?.parse::<isize>().ok()?;
                            let i = if index < 0 {
                                points.len().checked_sub(index.unsigned_abs())?
                            } else {
                                (index as usize).checked_sub(1)?
                            };
                            points.get(i).copied()
                        })
                        .collect::<Option<Vec<_>>>()
                        .context("índice OBJ inválido")?;
                    ensure!((3..=64).contains(&face.len()), "face inválida");
                    for i in 2..face.len() {
                        scene.0.push(([face[0], face[i - 1], face[i]], color));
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
                if let Some(region) = region {
                    let (cx, cz, scale) = map_transform(region);
                    *p = [(p[0] - cx) * scale, p[1] * scale, -(p[2] - cz) * scale];
                    continue;
                }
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

use costa_livre_launcher::studio::world::{CENTERS, Position};
pub fn landmarks(region: usize) -> &'static [(&'static str, f32, f32)] {
    match region {
        0 => &[
            ("Costa Motors", -16., 36.),
            ("Hotel", -55., 56.),
            ("Museu", -99., 98.),
            ("Academia", 31., 102.),
            ("Roda-gigante", 48., 120.),
            ("Marina", 85.5, 58.),
            ("Pesca no Cais", 24.2, 16.),
            ("Estação", -54., 99.),
        ],
        1 => &[
            ("Desafio de Drift", -20., 256.8),
            ("Restaurante", -69., 247.4),
            ("Praça do Cais", -50., 276.5),
            ("Letreiro", 47.3, 282.5),
        ],
        2 => &[
            ("Antutu Tuners", 18., 508.),
            ("Corrida de Rua", -42., 486.8),
        ],
        3 => &[
            ("Boate Vice Nights", -72., 707.),
            ("Arcade Neon", 18., 733.),
        ],
        4 => &[("Vila", 155., 62.), ("Atracadouro", 136.1, 62.)],
        _ => &[
            ("Entrada sul", -30., 168.),
            ("Calado", -30., 265.),
            ("Antutu", -30., 495.),
            ("Vice City", -30., 721.),
        ],
    }
}
fn map_transform(region: usize) -> (f32, f32, f32) {
    match region {
        0 => (-30., 60., 0.15),
        1..=3 => (-27., CENTERS[region - 1], 0.205),
        4 => (157., 64., 0.81),
        _ => (-30., 477., 0.063),
    }
}
impl Scene {
    pub fn map(region: usize, poi: usize, player: Option<Position>) -> Self {
        let mut s = Self::default();
        let (cx, cz, scale) = map_transform(region);
        let land = [68, 120, 109];
        let road = [39, 55, 72];
        let wall = [123, 181, 185];
        let mut add = |x: f32, z: f32, w: f32, d: f32, h: f32, c: Color| {
            s.block(
                [(x - cx) * scale, 0., -(z - cz) * scale],
                [w * scale, h, d * scale],
                c,
            )
        };
        match region {
            0 => {
                add(-32., 64., 226., 208., 0.12, land);
                for x in [-123., -79., -30., 18., 67.] {
                    add(x, 90., 9., 156., 0.17, road);
                }
                for z in [29., 76., 123.] {
                    add(-29., z, 212., 8., 0.18, road);
                }
                for (x, z, w, d, h) in [
                    (-55., 56., 27., 20., 5.),
                    (-8., 56., 17., 17., 2.),
                    (-99., 98., 26., 20., 2.),
                    (-54., 99., 23., 18., 2.),
                    (-10., 98., 21., 20., 3.),
                    (-102., 53., 21., 12., 2.),
                    (-102., 141., 24., 13., 2.),
                    (-54., 141., 22., 13., 2.),
                    (-16., 36., 13., 6., 1.),
                    (31., 102., 13., 16., 2.),
                ] {
                    add(x, z, w, d, h, wall)
                }
                add(82., 58., 10., 5., 0.2, [226, 189, 128]);
            }
            1..=3 => {
                add(-27., cz, 154., 130., 0.12, land);
                add(-30., cz, 26., 130., 0.17, road);
                add(-27., cz, 154., 8., 0.18, road);
                for (i, x) in [-91., -75., -59., -4., 12., 28.].into_iter().enumerate() {
                    let h = if region == 2 {
                        11 + 6 * (i % 4)
                    } else {
                        5 + region + 3 * (i % 3)
                    };
                    for sign in [-1., 1.] {
                        add(
                            x,
                            cz + sign * 37.,
                            11.,
                            (15 + 2 * (i % 3)) as f32,
                            h as f32 * scale,
                            wall,
                        )
                    }
                }
            }
            4 => {
                add(161., 64.5, 36., 31., 0.12, land);
                add(139.35, 62., 9.3, 4.8, 0.2, [214, 167, 118]);
                add(155., 62., 5., 5., 2., wall);
            }
            _ => {
                for z in CENTERS {
                    add(-27., z, 154., 130., 0.12, land);
                    add(-27., z, 154., 8., 0.18, road);
                }
                add(-30., 477., 26., 618., 0.17, road);
            }
        }
        s.add_markers(region, poi, player);
        s
    }
    pub fn add_markers(&mut self, region: usize, poi: usize, player: Option<Position>) {
        let (cx, cz, scale) = map_transform(region);
        for (i, (_, x, z)) in landmarks(region).iter().enumerate() {
            let selected = i == poi;
            self.block(
                [(*x - cx) * scale, 0., -(*z - cz) * scale],
                [0.65, if selected { 6.5 } else { 1. }, 0.65],
                if selected {
                    [255, 160, 61]
                } else {
                    [255, 237, 184]
                },
            );
        }
        if let Some(p) = player.filter(|p| p.region() == region) {
            self.block(
                [(p.x - cx) * scale, 0., -(p.z - cz) * scale],
                [1., 7., 1.],
                [90, 255, 167],
            );
        }
    }
    pub fn vehicle(id: usize, paint: i32, build: i64) -> Self {
        let colors = [
            [87, 92, 99],
            [51, 112, 89],
            [171, 61, 38],
            [61, 79, 99],
            [87, 105, 120],
            [211, 189, 150],
            [173, 24, 46],
            [173, 122, 28],
            [163, 163, 148],
            [46, 59, 64],
            [209, 184, 128],
            [156, 82, 28],
            [64, 69, 71],
            [92, 133, 145],
            [87, 99, 135],
            [166, 56, 89],
            [179, 196, 31],
            [166, 240, 31],
            [240, 125, 51],
            [128, 48, 102],
        ];
        let c = match paint {
            1 => [246, 106, 75],
            2 => [117, 222, 197],
            3 => [232, 189, 77],
            0 => costa_livre_launcher::studio::world::saved_paint(build)
                .unwrap_or(colors[id.min(19)]),
            _ => colors[id.min(19)],
        };
        if matches!(id, 11 | 12) {
            let mut s = Self::default();
            s.block([0., -0.1, 0.], [5., 0.1, 2.], [46, 62, 82]);
            let dark = [21, 31, 46];
            for x in [-1.3, 1.3] {
                for i in 0..24 {
                    let a = i as f32 * std::f32::consts::TAU / 24.;
                    s.block(
                        [x + 0.51 * a.cos(), 0.51 + 0.51 * a.sin(), 0.],
                        [0.2, 0.2, 0.34],
                        dark,
                    );
                }
                s.block([x, 0.5, 0.], [0.14, 0.82, 0.22], [171, 183, 190]);
            }
            s.block([0., 0.72, 0.], [2.65, 0.44, 0.55], c);
            s.block([-0.55, 1.16, 0.], [1.1, 0.11, 0.6], dark);
            s.block([0.54, 1.1, 0.], [0.85, 0.42, 0.6], c);
            s.block([1.29, 1.29, 0.], [0.1, 0.18, 1.12], dark);
            return s;
        }
        let mut s = Self::car(
            match id {
                18 | 19 => 1,
                8 => 2,
                _ => 0,
            },
            c,
        );
        use costa_livre_launcher::studio::world::part;
        if part(build, 6) > 0 {
            let h = 1.0 + 0.13 * f32::from(part(build, 6));
            for z in [-0.5, 0.5] {
                s.block([-1.85, 0.77, z], [0.10, h - 0.77, 0.10], [45, 53, 61]);
            }
            s.block([-1.85, h, 0.], [0.32, 0.08, 1.7], c);
        }
        if let Some(neon) = [[250, 71, 158], [36, 224, 224], [250, 184, 56]]
            .get(usize::from(part(build, 58)).wrapping_sub(1))
        {
            s.block([0., 0.13, 0.], [3.3, 0.07, 1.68], *neon);
        }
        let (length, height) = match id {
            8 => (0.8, 1.06),
            6 | 7 | 15..=17 => (1., 0.83),
            9 | 14 => (1.12, 1.03),
            18 | 19 => (1., 1.22),
            _ => (1., 1.),
        };
        for (triangle, _) in &mut s.0 {
            for v in triangle {
                v[0] *= length;
                v[1] *= height;
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exported_geometry_uses_world_coordinates_and_saved_paint() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("example.obj");
        std::fs::write(
            &path,
            "v -27 0 495\nv -26 0 495\nv -27 0 496\nusemtl body\nf -3 -2 -1\n",
        )
        .unwrap();
        std::fs::write(path.with_extension("mtl"), "newmtl body\nKd 1 0 0\n").unwrap();
        let map = Scene::read_obj(&path, Some(2), None).unwrap();
        assert_eq!(map.0[0].0[0], [0., 0., 0.]);
        assert_eq!(map.0[0].0[2], [0., 0., -0.205]);
        assert_eq!(map.0[0].1, [255, 0, 0]);
        let car = Scene::read_obj(&path, None, Some([2, 3, 4])).unwrap();
        assert_eq!(car.0[0].1, [2, 3, 4]);
    }
}
