use std::{fs, path::Path, time::Instant};

const WIDTH: usize = 128;
const HEIGHT: usize = 128;
const DEPTH: usize = 64;
const SLICE_PIXELS: usize = WIDTH * HEIGHT;
const TOTAL_VOXELS: usize = SLICE_PIXELS * DEPTH;

const SIGMA_S: f64 = 1.9;
const SIGMA_T: f64 = 1.0;

const SCALAR_RX: isize = 6;
const SCALAR_RY: isize = 6;
const SCALAR_RZ: isize = 3;
const TILE_SIZE: usize = 512;
const TILE_COUNT: usize = TOTAL_VOXELS / TILE_SIZE;

const VEC2_RX: isize = 3;
const VEC2_RY: isize = 3;
const VEC2_RZ: isize = 2;
const VEC2_PASSES: usize = 8;
const TEMPORAL_BOOST: f64 = 1.5;

struct Xoshiro256PlusPlus {
    state: [u64; 4],
}

impl Xoshiro256PlusPlus {
    fn from_seed(mut seed: u64) -> Self {
        let mut state = [0u64; 4];
        for slot in &mut state {
            seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = seed;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            *slot = z ^ (z >> 31);
        }
        Self { state }
    }

    fn next_u64(&mut self) -> u64 {
        let result =
            self.state[0].wrapping_add(self.state[3]).rotate_left(23).wrapping_add(self.state[0]);
        let t = self.state[1] << 17;
        self.state[2] ^= self.state[0];
        self.state[3] ^= self.state[1];
        self.state[1] ^= self.state[2];
        self.state[0] ^= self.state[3];
        self.state[2] ^= t;
        self.state[3] = self.state[3].rotate_left(45);
        result
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }
}

struct KernelOffset {
    dx: usize,
    dy: usize,
    dz: usize,
    weight: f32,
}

fn build_kernel(rx: isize, ry: isize, rz: isize, include_origin: bool) -> Vec<KernelOffset> {
    let mut offsets = Vec::new();
    let inv_2_sigma_s2 = 1.0 / (2.0 * SIGMA_S * SIGMA_S);
    let inv_2_sigma_t2 = 1.0 / (2.0 * SIGMA_T * SIGMA_T);
    for dz in -rz..=rz {
        for dy in -ry..=ry {
            for dx in -rx..=rx {
                if !include_origin && dx == 0 && dy == 0 && dz == 0 {
                    continue;
                }
                let s2 = (dx * dx + dy * dy) as f64;
                let t2 = (dz * dz) as f64;
                let mut weight = (-s2 * inv_2_sigma_s2 - t2 * inv_2_sigma_t2).exp();
                if dx == 0 && dy == 0 && dz != 0 {
                    weight += TEMPORAL_BOOST * (-t2 * inv_2_sigma_t2).exp();
                }
                offsets.push(KernelOffset {
                    dx: dx.rem_euclid(WIDTH as isize) as usize,
                    dy: dy.rem_euclid(HEIGHT as isize) as usize,
                    dz: dz.rem_euclid(DEPTH as isize) as usize,
                    weight: weight as f32,
                });
            }
        }
    }
    offsets
}

#[inline]
fn voxel_index(x: usize, y: usize, z: usize) -> usize {
    z * SLICE_PIXELS + y * WIDTH + x
}

#[inline]
fn voxel_coords(index: usize) -> (usize, usize, usize) {
    let z = index / SLICE_PIXELS;
    let rem = index - z * SLICE_PIXELS;
    let y = rem / WIDTH;
    let x = rem - y * WIDTH;
    (x, y, z)
}

fn recompute_tile_min(
    tile: usize,
    mask: &[u8],
    energy: &[f32],
    tile_val: &mut [f32],
    tile_idx: &mut [usize],
) {
    let start = tile * TILE_SIZE;
    let end = start + TILE_SIZE;
    let mut best_val = f32::INFINITY;
    let mut best_idx = usize::MAX;
    for i in start..end {
        if mask[i] == 0 {
            let e = energy[i];
            if e < best_val {
                best_val = e;
                best_idx = i;
            }
        }
    }
    tile_val[tile] = best_val;
    tile_idx[tile] = best_idx;
}

fn recompute_tile_max(
    tile: usize,
    mask: &[u8],
    energy: &[f32],
    tile_val: &mut [f32],
    tile_idx: &mut [usize],
) {
    let start = tile * TILE_SIZE;
    let end = start + TILE_SIZE;
    let mut best_val = f32::NEG_INFINITY;
    let mut best_idx = usize::MAX;
    for i in start..end {
        if mask[i] == 1 {
            let e = energy[i];
            if e > best_val {
                best_val = e;
                best_idx = i;
            }
        }
    }
    tile_val[tile] = best_val;
    tile_idx[tile] = best_idx;
}

fn find_global_min(tile_val: &[f32], tile_idx: &[usize]) -> usize {
    let mut best_val = f32::INFINITY;
    let mut best_idx = 0;
    for t in 0..TILE_COUNT {
        let v = tile_val[t];
        if v < best_val {
            best_val = v;
            best_idx = tile_idx[t];
        }
    }
    best_idx
}

fn find_global_max(tile_val: &[f32], tile_idx: &[usize]) -> usize {
    let mut best_val = f32::NEG_INFINITY;
    let mut best_idx = 0;
    for t in 0..TILE_COUNT {
        let v = tile_val[t];
        if v > best_val {
            best_val = v;
            best_idx = tile_idx[t];
        }
    }
    best_idx
}

fn splat_add(
    index: usize,
    kernel: &[KernelOffset],
    energy: &mut [f32],
    dirty: &mut Vec<usize>,
    dirty_flag: &mut [u8],
    tile_min_idx: &[usize],
) {
    let (cx, cy, cz) = voxel_coords(index);
    let center_tile = index / TILE_SIZE;
    if dirty_flag[center_tile] == 0 {
        dirty_flag[center_tile] = 1;
        dirty.push(center_tile);
    }
    for k in kernel {
        let nx = (cx + k.dx) & (WIDTH - 1);
        let ny = (cy + k.dy) & (HEIGHT - 1);
        let nz = (cz + k.dz) & (DEPTH - 1);
        let nidx = voxel_index(nx, ny, nz);
        energy[nidx] += k.weight;
        let tile = nidx / TILE_SIZE;
        if nidx == tile_min_idx[tile] && dirty_flag[tile] == 0 {
            dirty_flag[tile] = 1;
            dirty.push(tile);
        }
    }
}

fn splat_sub(
    index: usize,
    kernel: &[KernelOffset],
    energy: &mut [f32],
    dirty: &mut Vec<usize>,
    dirty_flag: &mut [u8],
    tile_max_idx: &[usize],
) {
    let (cx, cy, cz) = voxel_coords(index);
    let center_tile = index / TILE_SIZE;
    if dirty_flag[center_tile] == 0 {
        dirty_flag[center_tile] = 1;
        dirty.push(center_tile);
    }
    for k in kernel {
        let nx = (cx + k.dx) & (WIDTH - 1);
        let ny = (cy + k.dy) & (HEIGHT - 1);
        let nz = (cz + k.dz) & (DEPTH - 1);
        let nidx = voxel_index(nx, ny, nz);
        energy[nidx] -= k.weight;
        let tile = nidx / TILE_SIZE;
        if nidx == tile_max_idx[tile] && dirty_flag[tile] == 0 {
            dirty_flag[tile] = 1;
            dirty.push(tile);
        }
    }
}

fn splat_both(
    index: usize,
    sign: f32,
    kernel: &[KernelOffset],
    energy: &mut [f32],
    dirty: &mut Vec<usize>,
    dirty_flag: &mut [u8],
) {
    let (cx, cy, cz) = voxel_coords(index);
    let center_tile = index / TILE_SIZE;
    if dirty_flag[center_tile] == 0 {
        dirty_flag[center_tile] = 1;
        dirty.push(center_tile);
    }
    for k in kernel {
        let nx = (cx + k.dx) & (WIDTH - 1);
        let ny = (cy + k.dy) & (HEIGHT - 1);
        let nz = (cz + k.dz) & (DEPTH - 1);
        let nidx = voxel_index(nx, ny, nz);
        energy[nidx] += sign * k.weight;
        let tile = nidx / TILE_SIZE;
        if dirty_flag[tile] == 0 {
            dirty_flag[tile] = 1;
            dirty.push(tile);
        }
    }
}

fn generate_scalar(rng: &mut Xoshiro256PlusPlus) -> Vec<u8> {
    let kernel = build_kernel(SCALAR_RX, SCALAR_RY, SCALAR_RZ, true);
    let seed_per_slice = SLICE_PIXELS / 10;
    let seed_count = seed_per_slice * DEPTH;

    let mut initial_mask = vec![0u8; TOTAL_VOXELS];
    let mut initial_energy = vec![0.0f32; TOTAL_VOXELS];
    let mut perm: Vec<usize> = (0..SLICE_PIXELS).collect();

    for z in 0..DEPTH {
        for i in (1..SLICE_PIXELS).rev() {
            let j = rng.next_usize(i + 1);
            perm.swap(i, j);
        }
        for &p in &perm[..seed_per_slice] {
            let idx = z * SLICE_PIXELS + p;
            initial_mask[idx] = 1;
            let (cx, cy, cz) = voxel_coords(idx);
            for k in &kernel {
                let nx = (cx + k.dx) & (WIDTH - 1);
                let ny = (cy + k.dy) & (HEIGHT - 1);
                let nz = (cz + k.dz) & (DEPTH - 1);
                initial_energy[voxel_index(nx, ny, nz)] += k.weight;
            }
        }
    }

    let mut tile_min_val = vec![f32::INFINITY; TILE_COUNT];
    let mut tile_min_idx = vec![usize::MAX; TILE_COUNT];
    let mut tile_max_val = vec![f32::NEG_INFINITY; TILE_COUNT];
    let mut tile_max_idx = vec![usize::MAX; TILE_COUNT];
    for t in 0..TILE_COUNT {
        recompute_tile_min(t, &initial_mask, &initial_energy, &mut tile_min_val, &mut tile_min_idx);
        recompute_tile_max(t, &initial_mask, &initial_energy, &mut tile_max_val, &mut tile_max_idx);
    }

    let mut dirty = Vec::with_capacity(64);
    let mut dirty_flag = vec![0u8; TILE_COUNT];

    for _ in 0..20_000 {
        let cluster = find_global_max(&tile_max_val, &tile_max_idx);
        initial_mask[cluster] = 0;
        splat_both(cluster, -1.0, &kernel, &mut initial_energy, &mut dirty, &mut dirty_flag);
        for &t in &dirty {
            recompute_tile_min(
                t,
                &initial_mask,
                &initial_energy,
                &mut tile_min_val,
                &mut tile_min_idx,
            );
            recompute_tile_max(
                t,
                &initial_mask,
                &initial_energy,
                &mut tile_max_val,
                &mut tile_max_idx,
            );
            dirty_flag[t] = 0;
        }
        dirty.clear();

        let void_idx = find_global_min(&tile_min_val, &tile_min_idx);
        if void_idx == cluster {
            initial_mask[cluster] = 1;
            splat_both(cluster, 1.0, &kernel, &mut initial_energy, &mut dirty, &mut dirty_flag);
            for &t in &dirty {
                recompute_tile_min(
                    t,
                    &initial_mask,
                    &initial_energy,
                    &mut tile_min_val,
                    &mut tile_min_idx,
                );
                recompute_tile_max(
                    t,
                    &initial_mask,
                    &initial_energy,
                    &mut tile_max_val,
                    &mut tile_max_idx,
                );
                dirty_flag[t] = 0;
            }
            dirty.clear();
            break;
        }

        initial_mask[void_idx] = 1;
        splat_both(void_idx, 1.0, &kernel, &mut initial_energy, &mut dirty, &mut dirty_flag);
        for &t in &dirty {
            recompute_tile_min(
                t,
                &initial_mask,
                &initial_energy,
                &mut tile_min_val,
                &mut tile_min_idx,
            );
            recompute_tile_max(
                t,
                &initial_mask,
                &initial_energy,
                &mut tile_max_val,
                &mut tile_max_idx,
            );
            dirty_flag[t] = 0;
        }
        dirty.clear();
    }

    let mut ranks = vec![0u32; TOTAL_VOXELS];

    {
        let mut mask = initial_mask.clone();
        let mut energy = initial_energy.clone();
        for t in 0..TILE_COUNT {
            recompute_tile_max(t, &mask, &energy, &mut tile_max_val, &mut tile_max_idx);
        }
        for rank in (0..seed_count).rev() {
            let cluster = find_global_max(&tile_max_val, &tile_max_idx);
            mask[cluster] = 0;
            ranks[cluster] = rank as u32;
            splat_sub(cluster, &kernel, &mut energy, &mut dirty, &mut dirty_flag, &tile_max_idx);
            for &t in &dirty {
                recompute_tile_max(t, &mask, &energy, &mut tile_max_val, &mut tile_max_idx);
                dirty_flag[t] = 0;
            }
            dirty.clear();
        }
    }

    let half = TOTAL_VOXELS / 2;
    let mut mask = initial_mask;
    let mut energy = initial_energy;
    for t in 0..TILE_COUNT {
        recompute_tile_min(t, &mask, &energy, &mut tile_min_val, &mut tile_min_idx);
    }
    for rank in seed_count..half {
        let void_idx = find_global_min(&tile_min_val, &tile_min_idx);
        mask[void_idx] = 1;
        ranks[void_idx] = rank as u32;
        splat_add(void_idx, &kernel, &mut energy, &mut dirty, &mut dirty_flag, &tile_min_idx);
        for &t in &dirty {
            recompute_tile_min(t, &mask, &energy, &mut tile_min_val, &mut tile_min_idx);
            dirty_flag[t] = 0;
        }
        dirty.clear();
    }

    let kernel_sum: f32 = kernel.iter().map(|k| k.weight).sum();
    for i in 0..TOTAL_VOXELS {
        mask[i] = 1 - mask[i];
        energy[i] = kernel_sum - energy[i];
    }
    for t in 0..TILE_COUNT {
        recompute_tile_max(t, &mask, &energy, &mut tile_max_val, &mut tile_max_idx);
    }
    for rank in half..TOTAL_VOXELS {
        let cluster = find_global_max(&tile_max_val, &tile_max_idx);
        mask[cluster] = 0;
        ranks[cluster] = rank as u32;
        splat_sub(cluster, &kernel, &mut energy, &mut dirty, &mut dirty_flag, &tile_max_idx);
        for &t in &dirty {
            recompute_tile_max(t, &mask, &energy, &mut tile_max_val, &mut tile_max_idx);
            dirty_flag[t] = 0;
        }
        dirty.clear();
    }

    let mut output = vec![0u8; TOTAL_VOXELS];
    let mut slice_order: Vec<usize> = (0..SLICE_PIXELS).collect();
    for z in 0..DEPTH {
        let base = z * SLICE_PIXELS;
        slice_order.sort_unstable_by_key(|&p| ranks[base + p]);
        for (pos, &p) in slice_order.iter().enumerate() {
            output[base + p] = (pos / 64) as u8;
        }
    }
    output
}

fn build_sample_lut() -> Vec<f32> {
    let mut lut = vec![0.0f32; 256 * 256];
    let inv_255 = 1.0 / 255.0;
    for du in 0..256usize {
        let du_f = du as f64 * inv_255;
        for dv in 0..256usize {
            let dv_f = dv as f64 * inv_255;
            let dist = (du_f * du_f + dv_f * dv_f).sqrt();
            lut[du * 256 + dv] = (-dist).exp() as f32;
        }
    }
    lut
}

#[inline]
fn sample_energy(a: [u8; 2], b: [u8; 2], lut: &[f32]) -> f32 {
    let du = a[0].abs_diff(b[0]) as usize;
    let dv = a[1].abs_diff(b[1]) as usize;
    lut[du * 256 + dv]
}

fn pixel_energy_pair(
    idx: usize,
    skip_idx: usize,
    old_val: [u8; 2],
    new_val: [u8; 2],
    samples: &[[u8; 2]],
    kernel: &[KernelOffset],
    lut: &[f32],
) -> f32 {
    let (cx, cy, cz) = voxel_coords(idx);
    let mut delta = 0.0f32;
    for k in kernel {
        let nx = (cx + k.dx) & (WIDTH - 1);
        let ny = (cy + k.dy) & (HEIGHT - 1);
        let nz = (cz + k.dz) & (DEPTH - 1);
        let nidx = voxel_index(nx, ny, nz);
        if nidx == skip_idx {
            continue;
        }
        let neighbor = samples[nidx];
        delta += k.weight
            * (sample_energy(new_val, neighbor, lut) - sample_energy(old_val, neighbor, lut));
    }
    delta
}

fn generate_vec2(rng: &mut Xoshiro256PlusPlus) -> Vec<u8> {
    let kernel = build_kernel(VEC2_RX, VEC2_RY, VEC2_RZ, false);
    let lut = build_sample_lut();
    let mut samples = vec![[0u8; 2]; TOTAL_VOXELS];

    let mut slice_samples = Vec::with_capacity(SLICE_PIXELS);
    for z in 0..DEPTH {
        slice_samples.clear();
        for gy in 0..HEIGHT {
            for gx in 0..WIDTH {
                let u = (2 * gx + ((gx + gy + z) & 1)) as u8;
                let v = (2 * gy + ((gx + (gy >> 1) + z) & 1)) as u8;
                slice_samples.push([u, v]);
            }
        }
        for i in (1..SLICE_PIXELS).rev() {
            let j = rng.next_usize(i + 1);
            slice_samples.swap(i, j);
        }
        let base = z * SLICE_PIXELS;
        samples[base..base + SLICE_PIXELS].copy_from_slice(&slice_samples);
    }

    let mut accepted = 0usize;
    let total_attempts = VEC2_PASSES * TOTAL_VOXELS;
    for _ in 0..VEC2_PASSES {
        for z in 0..DEPTH {
            let base = z * SLICE_PIXELS;
            for p in 0..SLICE_PIXELS {
                let q = rng.next_usize(SLICE_PIXELS);
                if p == q {
                    continue;
                }
                let a = base + p;
                let b = base + q;
                let sa = samples[a];
                let sb = samples[b];
                if sa == sb {
                    continue;
                }
                let da = pixel_energy_pair(a, b, sa, sb, &samples, &kernel, &lut);
                let db = pixel_energy_pair(b, a, sb, sa, &samples, &kernel, &lut);
                if da + db < 0.0 {
                    samples[a] = sb;
                    samples[b] = sa;
                    accepted += 1;
                }
            }
        }
    }
    println!("vec2 annealing: accepted {accepted} / {total_attempts} swaps");

    let mut output = Vec::with_capacity(TOTAL_VOXELS * 2);
    for s in samples {
        output.push(s[0]);
        output.push(s[1]);
    }
    output
}

fn measure_channel_stats(data: &[u8], stride: usize, offset: usize) -> (f64, f64, f64) {
    let mut sum = 0.0f64;
    for i in 0..TOTAL_VOXELS {
        sum += f64::from(data[i * stride + offset]) / 255.0;
    }
    let mean = sum / TOTAL_VOXELS as f64;

    let mut spatial_var = 0.0f64;
    let mut temporal_var = 0.0f64;
    for z in 0..DEPTH {
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let mut s_avg = 0.0f64;
                for dy in [HEIGHT - 1, 0, 1] {
                    let ny = (y + dy) & (HEIGHT - 1);
                    for dx in [WIDTH - 1, 0, 1] {
                        let nx = (x + dx) & (WIDTH - 1);
                        let idx = voxel_index(nx, ny, z);
                        s_avg += f64::from(data[idx * stride + offset]) / 255.0;
                    }
                }
                s_avg /= 9.0;
                spatial_var += (s_avg - mean) * (s_avg - mean);

                let mut t_avg = 0.0f64;
                for dz in [DEPTH - 1, 0, 1] {
                    let nz = (z + dz) & (DEPTH - 1);
                    let idx = voxel_index(x, y, nz);
                    t_avg += f64::from(data[idx * stride + offset]) / 255.0;
                }
                t_avg /= 3.0;
                temporal_var += (t_avg - mean) * (t_avg - mean);
            }
        }
    }
    (mean, spatial_var / TOTAL_VOXELS as f64, temporal_var / TOTAL_VOXELS as f64)
}

fn main() {
    let out_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets").join("stbn");
    fs::create_dir_all(&out_dir).expect("create assets/stbn directory");

    let mut rng = Xoshiro256PlusPlus::from_seed(0x5742_4E5F_5241_4449);

    let t0 = Instant::now();
    let scalar = generate_scalar(&mut rng);
    let (s_mean, s_svar, s_tvar) = measure_channel_stats(&scalar, 1, 0);
    println!(
        "scalar generated in {:.2}s: mean={:.6}, spatial_3x3_var={:.6}, temporal_3_var={:.6}",
        t0.elapsed().as_secs_f64(),
        s_mean,
        s_svar,
        s_tvar
    );
    fs::write(out_dir.join("scalar_128x128x64.bin"), &scalar).expect("write scalar STBN");

    let t1 = Instant::now();
    let vec2 = generate_vec2(&mut rng);
    let (u_mean, u_svar, u_tvar) = measure_channel_stats(&vec2, 2, 0);
    let (v_mean, v_svar, v_tvar) = measure_channel_stats(&vec2, 2, 1);
    println!(
        "vec2 generated in {:.2}s: u(mean={:.6}, s_var={:.6}, t_var={:.6}), v(mean={:.6}, s_var={:.6}, t_var={:.6})",
        t1.elapsed().as_secs_f64(),
        u_mean,
        u_svar,
        u_tvar,
        v_mean,
        v_svar,
        v_tvar
    );
    fs::write(out_dir.join("vec2_128x128x64.bin"), &vec2).expect("write vec2 STBN");
}
