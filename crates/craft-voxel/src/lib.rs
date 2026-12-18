//! 体素世界：方块注册表、Chunk 稀疏存储、确定性地形生成、网格化、DDA 射线、爆炸破坏。
//!
//! 方块坐标与单位：每个方块占据 `[x, x+1) × [y, y+1) × [z, z+1)` 的世界空间；
//! Chunk 尺寸默认 32×32×32。

use craft_core::{IVec3, RayHit, TerrainQuery, Vec3};
use std::collections::{BTreeSet, HashMap};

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
        todo!("implement BlockRegistry::default_blocks")
    }

    pub fn register(&mut self, _def: BlockDef) -> Result<(), String> {
        todo!("implement BlockRegistry::register")
    }

    pub fn get(&self, id: BlockId) -> Option<&BlockDef> {
        todo!("implement BlockRegistry::get")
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
}

impl Chunk {
    pub fn new() -> Self {
        Self {
            blocks: vec![BlockId::AIR; CHUNK_VOLUME],
        }
    }

    /// 读取局部坐标 `[0, CHUNK_SIZE)`；越界返回 AIR。
    pub fn get(&self, _x: i32, _y: i32, _z: i32) -> BlockId {
        todo!("implement Chunk::get")
    }

    /// 写入局部坐标；越界忽略并返回 false；值实际变化返回 true。
    pub fn set(&mut self, _x: i32, _y: i32, _z: i32, _id: BlockId) -> bool {
        todo!("implement Chunk::set")
    }

    pub fn is_empty(&self) -> bool {
        todo!("implement Chunk::is_empty")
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
pub struct VoxelWorld {
    _placeholder: (),
}

impl VoxelWorld {
    pub fn new(_registry: BlockRegistry) -> Self {
        todo!("implement VoxelWorld::new")
    }

    /// 确定性地形生成：相同 seed 与配置必须生成完全一致的世界。
    pub fn generate(_registry: BlockRegistry, _cfg: &WorldGenConfig) -> Self {
        todo!("implement VoxelWorld::generate")
    }

    pub fn registry(&self) -> &BlockRegistry {
        todo!("implement VoxelWorld::registry")
    }

    /// 读取世界方块坐标；未加载/不存在返回 AIR。
    pub fn get_block(&self, _pos: IVec3) -> BlockId {
        todo!("implement VoxelWorld::get_block")
    }

    /// 写入方块；值变化返回 true，并将所在 Chunk（及边界相邻 Chunk）标脏。
    pub fn set_block(&mut self, _pos: IVec3, _block: BlockId) -> bool {
        todo!("implement VoxelWorld::set_block")
    }

    /// 取出并清空所有脏 Chunk，按坐标升序返回。
    pub fn take_dirty_chunks(&mut self) -> Vec<IVec3> {
        todo!("implement VoxelWorld::take_dirty_chunks")
    }

    pub fn mark_all_dirty(&mut self) {
        todo!("implement VoxelWorld::mark_all_dirty")
    }

    /// 指定列最高实心方块顶面的世界 Y（约定顶部 y = 方块 y + 1）。
    pub fn surface_top(&self, _x: i32, _z: i32, _max_y: i32) -> Option<f32> {
        todo!("implement VoxelWorld::surface_top")
    }

    /// 为导航网格采样高度：在 `[x0, x0 + width*cell)` × `[z0, z0 + depth*cell)` 范围，
    /// 每个单元取中心列的地表高度；无实心块返回 None。
    /// 返回长度 `width * depth`，行主序（`z * width + x`）。
    pub fn nav_heights(
        &self,
        _x0: i32,
        _z0: i32,
        _width: usize,
        _depth: usize,
        _cell: i32,
        _max_y: i32,
    ) -> Vec<Option<f32>> {
        todo!("implement VoxelWorld::nav_heights")
    }

    /// 球形爆炸破坏：移除范围内满足抗爆条件的实心方块，标记脏块，返回被移除方块坐标（排序）。
    pub fn explode(&mut self, _center: Vec3, _radius: f32) -> Vec<IVec3> {
        todo!("implement VoxelWorld::explode")
    }

    pub fn solid_count(&self) -> usize {
        todo!("implement VoxelWorld::solid_count")
    }

    pub fn chunk_count(&self) -> usize {
        todo!("implement VoxelWorld::chunk_count")
    }
}

impl TerrainQuery for VoxelWorld {
    fn is_solid(&self, _x: i32, _y: i32, _z: i32) -> bool {
        todo!("implement TerrainQuery::is_solid for VoxelWorld")
    }

    fn surface_height(&self, _x: i32, _z: i32) -> Option<f32> {
        todo!("implement TerrainQuery::surface_height for VoxelWorld")
    }

    fn raycast(&self, _origin: Vec3, _dir: Vec3, _max_distance: f32) -> Option<RayHit> {
        todo!("implement TerrainQuery::raycast for VoxelWorld")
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
pub fn mesh_chunk(_world: &VoxelWorld, _chunk_pos: IVec3) -> MeshData {
    todo!("implement mesh_chunk")
}

/// 供集成/内部使用：标记当前世界脏块集合类型约定（保持有序）。
#[allow(dead_code)]
type DirtySet = BTreeSet<IVec3>;
#[allow(dead_code)]
type ChunkMap = HashMap<IVec3, Chunk>;
