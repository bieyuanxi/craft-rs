//! 体素世界：方块注册表、Chunk 稀疏存储、确定性地形生成、网格化、DDA 射线、爆炸破坏。
//!
//! 方块坐标与单位：每个方块占据 `[x, x+1) × [y, y+1) × [z, z+1)` 的世界空间；
//! Chunk 尺寸默认 32×32×32。

use craft_core::{IVec3, RayHit, TerrainQuery, Vec3};
use std::collections::{BTreeSet, HashMap};

mod mesh;
mod noise;
mod ray;
#[cfg(test)]
mod tests;

pub const CHUNK_SIZE: i32 = 32;
pub const CHUNK_VOLUME: usize = (CHUNK_SIZE * CHUNK_SIZE * CHUNK_SIZE) as usize;

/// 默认方块编号约定（`BlockRegistry::default_blocks` 必须使用这些编号）。
pub mod block_ids {
    pub const AIR: u16 = 0;
    pub const GRASS: u16 = 1;
    pub const DIRT: u16 = 2;
    pub const STONE: u16 = 3;
    pub const SAND: u16 = 4;
    pub const WOOD: u16 = 5;
    pub const BRICK: u16 = 6;
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct BlockId(pub u16);

impl BlockId {
    pub const AIR: Self = BlockId(block_ids::AIR);

    pub const fn is_air(self) -> bool {
        self.0 == 0
    }
}

/// 方块定义（颜色为线性 RGB，用于顶点色与着色）。
#[derive(Clone, Debug)]
pub struct BlockDef {
    pub id: BlockId,
    pub name: String,
    /// 是否阻挡单位与弹丸。
    pub solid: bool,
    /// 是否遮挡相邻面（用于面剔除）。
    pub opaque: bool,
    /// 是否允许单位站立/行走。
    pub walkable: bool,
    /// 线性 RGB 颜色。
    pub color: [f32; 3],
    /// 硬度（挖掘/破坏用，占位）。
    pub hardness: f32,
    /// 抗爆系数：爆炸半径内 `blast_resistance <= 爆炸等效强度` 的方块被移除。
    pub blast_resistance: f32,
}

#[derive(Clone, Debug)]
pub struct BlockRegistry {
    blocks: Vec<BlockDef>,
}

impl BlockRegistry {
    /// 默认方块表：air、grass、dirt、stone、sand、wood、brick。
    pub fn default_blocks() -> Self {
        let mut reg = Self { blocks: Vec::new() };
        let defs = [
            (
                block_ids::AIR,
                "air",
                false,
                false,
                false,
                [0.0, 0.0, 0.0],
                0.0,
                0.0,
            ),
            (
                block_ids::GRASS,
                "grass",
                true,
                true,
                true,
                [0.13, 0.52, 0.13],
                0.6,
                1.0,
            ),
            (
                block_ids::DIRT,
                "dirt",
                true,
                true,
                true,
                [0.42, 0.28, 0.15],
                0.5,
                1.0,
            ),
            (
                block_ids::STONE,
                "stone",
                true,
                true,
                true,
                [0.50, 0.50, 0.52],
                1.5,
                4.0,
            ),
            (
                block_ids::SAND,
                "sand",
                true,
                true,
                true,
                [0.84, 0.76, 0.44],
                0.5,
                1.0,
            ),
            (
                block_ids::WOOD,
                "wood",
                true,
                true,
                true,
                [0.46, 0.29, 0.13],
                1.2,
                2.0,
            ),
            (
                block_ids::BRICK,
                "brick",
                true,
                true,
                true,
                [0.65, 0.18, 0.14],
                2.0,
                5.0,
            ),
        ];
        for (id, name, solid, opaque, walkable, color, hardness, blast_resistance) in defs {
            reg.register(BlockDef {
                id: BlockId(id),
                name: name.to_owned(),
                solid,
                opaque,
                walkable,
                color,
                hardness,
                blast_resistance,
            })
            .expect("default block table is valid");
        }
        reg
    }

    pub fn register(&mut self, def: BlockDef) -> Result<(), String> {
        if def.name.trim().is_empty() {
            return Err("block name must not be empty".to_string());
        }
        let expected = self.blocks.len();
        if def.id.0 as usize != expected {
            return Err(format!(
                "block id {} does not match next registry index {}",
                def.id.0, expected
            ));
        }
        if self.blocks.iter().any(|b| b.name == def.name) {
            return Err(format!("duplicate block name: {}", def.name));
        }
        self.blocks.push(def);
        Ok(())
    }

    pub fn get(&self, id: BlockId) -> Option<&BlockDef> {
        self.blocks.get(id.0 as usize)
    }

    pub fn blocks(&self) -> &[BlockDef] {
        &self.blocks
    }
}

impl Default for BlockRegistry {
    fn default() -> Self {
        Self::default_blocks()
    }
}

/// 单个 32³ 方块块，以稀疏/压缩方式存储均可，对外保持值语义。
#[derive(Clone, Debug)]
pub struct Chunk {
    blocks: Vec<BlockId>,
    non_air: usize,
}

impl Chunk {
    pub fn new() -> Self {
        Self {
            blocks: vec![BlockId::AIR; CHUNK_VOLUME],
            non_air: 0,
        }
    }

    #[inline]
    fn index(x: i32, y: i32, z: i32) -> usize {
        (x + z * CHUNK_SIZE + y * CHUNK_SIZE * CHUNK_SIZE) as usize
    }

    /// 读取局部坐标 `[0, CHUNK_SIZE)`；越界返回 AIR。
    pub fn get(&self, x: i32, y: i32, z: i32) -> BlockId {
        if !(0..CHUNK_SIZE).contains(&x)
            || !(0..CHUNK_SIZE).contains(&y)
            || !(0..CHUNK_SIZE).contains(&z)
        {
            return BlockId::AIR;
        }
        self.blocks[Self::index(x, y, z)]
    }

    /// 写入局部坐标；越界忽略并返回 false；值实际变化返回 true。
    pub fn set(&mut self, x: i32, y: i32, z: i32, id: BlockId) -> bool {
        if !(0..CHUNK_SIZE).contains(&x)
            || !(0..CHUNK_SIZE).contains(&y)
            || !(0..CHUNK_SIZE).contains(&z)
        {
            return false;
        }
        let idx = Self::index(x, y, z);
        let old = self.blocks[idx];
        if old == id {
            return false;
        }
        match (old.is_air(), id.is_air()) {
            (true, false) => self.non_air += 1,
            (false, true) => self.non_air -= 1,
            _ => {}
        }
        self.blocks[idx] = id;
        true
    }

    pub fn is_empty(&self) -> bool {
        self.non_air == 0
    }
}

impl Default for Chunk {
    fn default() -> Self {
        Self::new()
    }
}

/// 地形生成参数（确定性噪声 + 分层填充分块）。
#[derive(Clone, Debug)]
pub struct WorldGenConfig {
    pub seed: u64,
    /// 地图 X 方向方块数。
    pub size_x: usize,
    /// 地图 Z 方向方块数。
    pub size_z: usize,
    /// 最大高度（用于生成与查询边界，默认 64）。
    pub max_height: usize,
    /// 基础地表高度。
    pub base_height: f32,
    /// 山丘起伏振幅。
    pub hill_amplitude: f32,
}

impl Default for WorldGenConfig {
    fn default() -> Self {
        Self {
            seed: 1,
            size_x: 256,
            size_z: 256,
            max_height: 64,
            base_height: 10.0,
            hill_amplitude: 8.0,
        }
    }
}

/// 世界生成与体素修改。
#[derive(Clone)]
pub struct VoxelWorld {
    registry: BlockRegistry,
    chunks: ChunkMap,
    dirty: DirtySet,
    solid_count: usize,
    /// 已知列的缓存：值为该列最高实心方块顶面 Y（block_y + 1，仅统计 y >= 0）。
    column_tops: HashMap<(i32, i32), Option<i32>>,
    /// 已知实心方块的最大世界 Y（仅统计 y >= 0；删除后不回缩，仅作为扫描上界）。
    max_y: i32,
    /// 所有已存在 Chunk 的包围盒（按 Chunk 坐标），用于射线快速剔除。
    chunk_bounds: Option<(IVec3, IVec3)>,
}

impl VoxelWorld {
    pub fn new(registry: BlockRegistry) -> Self {
        Self {
            registry,
            chunks: HashMap::new(),
            dirty: BTreeSet::new(),
            solid_count: 0,
            column_tops: HashMap::new(),
            max_y: -1,
            chunk_bounds: None,
        }
    }

    /// 确定性地形生成：相同 seed 与配置必须生成完全一致的世界。
    pub fn generate(registry: BlockRegistry, cfg: &WorldGenConfig) -> Self {
        let mut world = Self::new(registry);
        if cfg.size_x == 0 || cfg.size_z == 0 || cfg.max_height == 0 {
            return world;
        }
        let max_h_idx = (cfg.max_height - 1).min(i32::MAX as usize) as i32;
        let lower_h = if max_h_idx >= 1 { 1 } else { 0 };
        let grass = BlockId(block_ids::GRASS);
        let dirt = BlockId(block_ids::DIRT);
        let stone = BlockId(block_ids::STONE);
        let sand = BlockId(block_ids::SAND);
        let base = cfg.base_height;
        let amp = cfg.hill_amplitude;
        let noise_scale = 0.06_f32;

        for z in 0..cfg.size_z {
            let z_i = match i32::try_from(z) {
                Ok(v) => v,
                Err(_) => continue,
            };
            for x in 0..cfg.size_x {
                let x_i = match i32::try_from(x) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let n = noise::fbm(cfg.seed, x as f32 * noise_scale, z as f32 * noise_scale);
                let hf = base + (n * 2.0 - 1.0) * amp;
                let h = (hf.round() as i32).clamp(lower_h, max_h_idx);
                let surface = if (h as f32) < base - 2.0 { sand } else { grass };
                let mut column_blocks = 0usize;
                for y in 0..=h {
                    // 世界底层不变量：每列 y = 0 始终为不可破坏的实心石头底板。
                    let id = if y == 0 {
                        stone
                    } else if y == h {
                        surface
                    } else if y >= h - 3 {
                        dirt
                    } else {
                        stone
                    };
                    let cpos = IVec3::new(
                        x_i.div_euclid(CHUNK_SIZE),
                        y.div_euclid(CHUNK_SIZE),
                        z_i.div_euclid(CHUNK_SIZE),
                    );
                    let chunk = world.chunks.entry(cpos).or_default();
                    chunk.set(
                        x_i.rem_euclid(CHUNK_SIZE),
                        y.rem_euclid(CHUNK_SIZE),
                        z_i.rem_euclid(CHUNK_SIZE),
                        id,
                    );
                    column_blocks += 1;
                }
                world.solid_count += column_blocks;
                world
                    .column_tops
                    .insert((x_i, z_i), Some(h.saturating_add(1)));
            }
        }
        world.max_y = max_h_idx;
        world.recompute_chunk_bounds();
        world
    }

    pub fn registry(&self) -> &BlockRegistry {
        &self.registry
    }

    /// 读取世界方块坐标；未加载/不存在返回 AIR。
    pub fn get_block(&self, pos: IVec3) -> BlockId {
        let cpos = Self::chunk_coord(pos);
        let lx = pos.x.rem_euclid(CHUNK_SIZE);
        let ly = pos.y.rem_euclid(CHUNK_SIZE);
        let lz = pos.z.rem_euclid(CHUNK_SIZE);
        self.chunks
            .get(&cpos)
            .map_or(BlockId::AIR, |c| c.get(lx, ly, lz))
    }

    #[inline]
    fn chunk_coord(pos: IVec3) -> IVec3 {
        IVec3::new(
            pos.x.div_euclid(CHUNK_SIZE),
            pos.y.div_euclid(CHUNK_SIZE),
            pos.z.div_euclid(CHUNK_SIZE),
        )
    }

    #[inline]
    fn is_solid_id(&self, id: BlockId) -> bool {
        !id.is_air() && self.registry.get(id).is_some_and(|d| d.solid)
    }

    #[inline]
    fn is_opaque_id(&self, id: BlockId) -> bool {
        !id.is_air() && self.registry.get(id).is_some_and(|d| d.opaque)
    }

    /// 写入方块；值变化返回 true，并将所在 Chunk（及边界相邻 Chunk）标脏。
    /// 未注册的非 AIR 方块编号会被拒绝并返回 false（不写入）。
    pub fn set_block(&mut self, pos: IVec3, block: BlockId) -> bool {
        if !block.is_air() && self.registry.get(block).is_none() {
            return false;
        }
        let old = self.get_block(pos);
        if old == block {
            return false;
        }
        let cpos = Self::chunk_coord(pos);
        let lx = pos.x.rem_euclid(CHUNK_SIZE);
        let ly = pos.y.rem_euclid(CHUNK_SIZE);
        let lz = pos.z.rem_euclid(CHUNK_SIZE);
        let mut removed_chunk = false;
        if block.is_air() {
            let Some(chunk) = self.chunks.get_mut(&cpos) else {
                return false;
            };
            if !chunk.set(lx, ly, lz, block) {
                return false;
            }
            removed_chunk = chunk.is_empty();
        } else {
            if let std::collections::hash_map::Entry::Vacant(entry) = self.chunks.entry(cpos) {
                entry.insert(Chunk::new());
                self.note_chunk_inserted(cpos);
            }
            let Some(chunk) = self.chunks.get_mut(&cpos) else {
                return false;
            };
            if !chunk.set(lx, ly, lz, block) {
                return false;
            }
        }
        if removed_chunk {
            self.chunks.remove(&cpos);
            self.note_chunk_removed(cpos);
        }

        let old_solid = self.is_solid_id(old);
        let new_solid = self.is_solid_id(block);
        match (old_solid, new_solid) {
            (true, false) => self.solid_count = self.solid_count.saturating_sub(1),
            (false, true) => self.solid_count += 1,
            _ => {}
        }
        if new_solid && pos.y >= 0 {
            self.max_y = self.max_y.max(pos.y);
        }

        // 地表语义统一只考虑 y >= 0：负 y 写入安全但不参与地表高度与列高缓存。
        if pos.y >= 0 {
            let key = (pos.x, pos.z);
            if new_solid && !old_solid {
                let top = pos.y.saturating_add(1);
                let entry = self.column_tops.entry(key).or_insert(None);
                if entry.is_none_or(|cur| top > cur) {
                    *entry = Some(top);
                }
            } else if old_solid && !new_solid {
                let removed_top = pos.y.saturating_add(1);
                let needs_recompute = match self.column_tops.get(&key) {
                    Some(Some(cur)) => *cur == removed_top,
                    _ => true,
                };
                if needs_recompute {
                    let top = self.compute_column_top(pos.x, pos.z);
                    self.column_tops.insert(key, top);
                }
            }
        }

        self.dirty.insert((cpos.x, cpos.y, cpos.z));
        if lx == 0 {
            self.mark_neighbor_dirty(cpos - IVec3::X);
        } else if lx == CHUNK_SIZE - 1 {
            self.mark_neighbor_dirty(cpos + IVec3::X);
        }
        if ly == 0 {
            self.mark_neighbor_dirty(cpos - IVec3::Y);
        } else if ly == CHUNK_SIZE - 1 {
            self.mark_neighbor_dirty(cpos + IVec3::Y);
        }
        if lz == 0 {
            self.mark_neighbor_dirty(cpos - IVec3::Z);
        } else if lz == CHUNK_SIZE - 1 {
            self.mark_neighbor_dirty(cpos + IVec3::Z);
        }
        true
    }

    fn mark_neighbor_dirty(&mut self, npos: IVec3) {
        self.dirty.insert((npos.x, npos.y, npos.z));
    }

    fn note_chunk_inserted(&mut self, cpos: IVec3) {
        self.chunk_bounds = Some(match self.chunk_bounds {
            None => (cpos, cpos),
            Some((lo, hi)) => (
                IVec3::new(lo.x.min(cpos.x), lo.y.min(cpos.y), lo.z.min(cpos.z)),
                IVec3::new(hi.x.max(cpos.x), hi.y.max(cpos.y), hi.z.max(cpos.z)),
            ),
        });
    }

    fn recompute_chunk_bounds(&mut self) {
        let mut bounds: Option<(IVec3, IVec3)> = None;
        for &p in self.chunks.keys() {
            bounds = Some(match bounds {
                None => (p, p),
                Some((lo, hi)) => (
                    IVec3::new(lo.x.min(p.x), lo.y.min(p.y), lo.z.min(p.z)),
                    IVec3::new(hi.x.max(p.x), hi.y.max(p.y), hi.z.max(p.z)),
                ),
            });
        }
        self.chunk_bounds = bounds;
    }

    fn note_chunk_removed(&mut self, cpos: IVec3) {
        let Some((lo, hi)) = self.chunk_bounds else {
            return;
        };
        let touches_bound = cpos.x == lo.x
            || cpos.x == hi.x
            || cpos.y == lo.y
            || cpos.y == hi.y
            || cpos.z == lo.z
            || cpos.z == hi.z;
        if touches_bound {
            self.recompute_chunk_bounds();
        }
    }

    /// 计算列的最高实心方块顶面（仅统计 y >= 0）。
    fn compute_column_top(&self, x: i32, z: i32) -> Option<i32> {
        if self.max_y < 0 {
            return None;
        }
        let mut y = self.max_y;
        loop {
            if self.is_solid_id(self.get_block(IVec3::new(x, y, z))) {
                return Some(y.saturating_add(1));
            }
            if y == 0 {
                break;
            }
            y -= 1;
        }
        None
    }

    /// 取出并清空所有脏 Chunk，按坐标升序返回。
    pub fn take_dirty_chunks(&mut self) -> Vec<IVec3> {
        std::mem::take(&mut self.dirty)
            .into_iter()
            .map(|(x, y, z)| IVec3::new(x, y, z))
            .collect()
    }

    pub fn mark_all_dirty(&mut self) {
        self.dirty
            .extend(self.chunks.keys().map(|p| (p.x, p.y, p.z)));
    }

    /// 指定列最高实心方块顶面的世界 Y（约定顶部 y = 方块 y + 1）。
    /// 仅统计 `0 <= 方块 y <= max_y` 的实心方块；负 y 方块不参与地表语义。
    pub fn surface_top(&self, x: i32, z: i32, max_y: i32) -> Option<f32> {
        if max_y < 0 {
            return None;
        }
        if let Some(cached) = self.column_tops.get(&(x, z)) {
            let top = (*cached)?;
            if top >= 1 && top - 1 <= max_y {
                return Some(top as f32);
            }
        }
        let scan_top = max_y.min(self.max_y);
        if scan_top < 0 {
            return None;
        }
        let mut y = scan_top;
        loop {
            if self.is_solid_id(self.get_block(IVec3::new(x, y, z))) {
                return Some(y as f32 + 1.0);
            }
            if y == 0 {
                break;
            }
            y -= 1;
        }
        None
    }

    /// 为导航网格采样高度：在 `[x0, x0 + width*cell)` × `[z0, z0 + depth*cell)` 范围，
    /// 每个单元取中心列的地表高度；无实心块返回 None。
    /// 返回长度 `width * depth`，行主序（`z * width + x`）。
    pub fn nav_heights(
        &self,
        x0: i32,
        z0: i32,
        width: usize,
        depth: usize,
        cell: i32,
        max_y: i32,
    ) -> Vec<Option<f32>> {
        let Some(len) = width.checked_mul(depth) else {
            return Vec::new();
        };
        if cell <= 0 || len == 0 {
            return vec![None; len];
        }
        let cell_i = i64::from(cell);
        let half = cell_i / 2;
        let mut out = Vec::with_capacity(len);
        for dz in 0..depth {
            let wz = i64::from(z0) + dz as i64 * cell_i + half;
            for dx in 0..width {
                let wx = i64::from(x0) + dx as i64 * cell_i + half;
                let value = match (i32::try_from(wx), i32::try_from(wz)) {
                    (Ok(wx), Ok(wz)) => self.surface_top(wx, wz, max_y),
                    _ => None,
                };
                out.push(value);
            }
        }
        out
    }

    /// 球形爆炸破坏：移除范围内满足抗爆条件的实心方块，标记脏块，返回被移除方块坐标（排序）。
    pub fn explode(&mut self, center: Vec3, radius: f32) -> Vec<IVec3> {
        if !radius.is_finite()
            || radius <= 0.0
            || !center.x.is_finite()
            || !center.y.is_finite()
            || !center.z.is_finite()
        {
            return Vec::new();
        }
        let min_x = (center.x - radius).floor() as i32 - 1;
        let max_x = (center.x + radius).floor() as i32 + 1;
        let max_y = (center.y + radius).floor() as i32 + 1;
        let min_z = (center.z - radius).floor() as i32 - 1;
        let max_z = (center.z + radius).floor() as i32 + 1;
        // 世界底层不变量：y <= 0 是不可破坏底板（生成世界每列 y = 0 为实心石头），
        // 爆炸永远不移除 y <= 0 的方块，保证列地表不会缺失。
        let min_y = ((center.y - radius).floor() as i32 - 1).max(1);
        let r2 = radius * radius;
        let mut removed = Vec::new();
        for y in min_y..=max_y {
            for z in min_z..=max_z {
                for x in min_x..=max_x {
                    let pos = IVec3::new(x, y, z);
                    let id = self.get_block(pos);
                    if id.is_air() {
                        continue;
                    }
                    let Some(def) = self.registry.get(id) else {
                        continue;
                    };
                    // 抗爆契约：blast_resistance <= radius（等效强度）时移除。
                    if !def.solid || def.blast_resistance.is_nan() || def.blast_resistance > radius
                    {
                        continue;
                    }
                    let dx = x as f32 + 0.5 - center.x;
                    let dy = y as f32 + 0.5 - center.y;
                    let dz = z as f32 + 0.5 - center.z;
                    if dx * dx + dy * dy + dz * dz <= r2 && self.set_block(pos, BlockId::AIR) {
                        removed.push(pos);
                    }
                }
            }
        }
        removed.sort_by_key(|p| (p.x, p.y, p.z));
        removed
    }

    pub fn solid_count(&self) -> usize {
        self.solid_count
    }

    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// 世界内容确定性哈希（FNV-1a 64）：按 Chunk 坐标升序遍历全部方块与实心计数。
    /// 用于校验主线程渲染副本与权威地形是否发生漂移（仅测试/诊断路径调用）。
    pub fn content_hash(&self) -> u64 {
        fn write_u64(h: &mut u64, v: u64) {
            for b in v.to_le_bytes() {
                *h ^= u64::from(b);
                *h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        let mut keys: Vec<IVec3> = self.chunks.keys().copied().collect();
        keys.sort_by_key(|p| (p.x, p.y, p.z));
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        write_u64(&mut h, self.solid_count as u64);
        write_u64(&mut h, keys.len() as u64);
        for key in keys {
            write_u64(&mut h, key.x as i64 as u64);
            write_u64(&mut h, key.y as i64 as u64);
            write_u64(&mut h, key.z as i64 as u64);
            if let Some(chunk) = self.chunks.get(&key) {
                for block in &chunk.blocks {
                    write_u64(&mut h, u64::from(block.0));
                }
            }
        }
        h
    }
}

impl TerrainQuery for VoxelWorld {
    fn is_solid(&self, x: i32, y: i32, z: i32) -> bool {
        let id = self.get_block(IVec3::new(x, y, z));
        self.registry.get(id).is_some_and(|d| d.solid)
    }

    fn surface_height(&self, x: i32, z: i32) -> Option<f32> {
        self.surface_top(x, z, i32::MAX)
    }

    fn raycast(&self, origin: Vec3, dir: Vec3, max_distance: f32) -> Option<RayHit> {
        ray::raycast(self, origin, dir, max_distance)
    }
}

/// 网格顶点数据（世界坐标），供渲染层转换为 GPU 网格。
#[derive(Clone, Debug, Default)]
pub struct MeshData {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub colors: Vec<[f32; 4]>,
    pub indices: Vec<u32>,
}

impl MeshData {
    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }
}

/// 为单个 Chunk 生成仅包含暴露面的网格（面剔除 + 贪心合并 + 顶点色/AO 可选）。
/// 顶点坐标使用**世界坐标**（方块占据 [x,x+1] 等），渲染层直接以原点放置。
pub fn mesh_chunk(world: &VoxelWorld, chunk_pos: IVec3) -> MeshData {
    mesh::mesh_chunk(world, chunk_pos)
}

/// 供集成/内部使用：标记当前世界脏块集合类型约定（保持有序）。
type DirtySet = BTreeSet<(i32, i32, i32)>;
type ChunkMap = HashMap<IVec3, Chunk>;
