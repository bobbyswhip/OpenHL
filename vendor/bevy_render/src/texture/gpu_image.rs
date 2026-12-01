use crate::{
    render_asset::{AssetExtractionError, PrepareAssetError, RenderAsset},
    render_resource::{DefaultImageSampler, Sampler, Texture, TextureView},
    renderer::{RenderDevice, RenderQueue},
};
use bevy_asset::{AssetId, RenderAssetUsages};
use bevy_ecs::system::{lifetimeless::SRes, SystemParamItem};
use bevy_image::{Image, ImageSampler};
use bevy_log::warn;
use bevy_math::{AspectRatio, UVec2};
use wgpu::{Extent3d, TexelCopyBufferLayout, TextureFormat, TextureUsages};
use wgpu_types::{TextureDescriptor, TextureViewDescriptor};

/// The GPU-representation of an [`Image`].
/// Consists of the [`Texture`], its [`TextureView`] and the corresponding [`Sampler`], and the texture's size.
#[derive(Debug, Clone)]
pub struct GpuImage {
    pub texture: Texture,
    pub texture_view: TextureView,
    pub sampler: Sampler,
    pub texture_descriptor: TextureDescriptor<Option<&'static str>, &'static [TextureFormat]>,
    pub texture_view_descriptor: Option<TextureViewDescriptor<Option<&'static str>>>,
    pub had_data: bool,
}

/// OpenHL patch (rc90 perf, broom-flight hitches): an image bigger than this many bytes with no
/// previous texture to write into is created empty and its data written in pieces (whole mips,
/// row bands of a big mip, depth-slice bands of a 3D texture) inside the frame's
/// `RenderAssetBytesPerFrame` budget, over as many frames as it takes; it stays queued
/// (`RetryNextUpdate`) and binds only once its last piece is written. Stock Bevy wrote any image in
/// one frame however big (a 100 MiB probe atlas or a 27 MiB terrain array: 60-170 ms render-world
/// frames). `OPENHL_IMAGE_CHUNK_MIB=<MiB>` (default 4), `0` = stock. Only with a byte budget set.
pub fn openhl_image_chunk_bytes() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        let mib = std::env::var("OPENHL_IMAGE_CHUNK_MIB").ok().and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(4.0);
        (mib.max(0.0) * 1048576.0) as usize
    })
}

/// OpenHL patch (rc90): one `write_texture` of a chunked upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenhlPiece {
    pub mip: u32,
    pub origin: [u32; 3],
    pub extent: [u32; 3],
    pub offset: usize,
    pub len: usize,
    pub bytes_per_row: u32,
    pub rows_per_image: u32,
}

/// OpenHL patch (rc90): the pieces (at most `max_piece` bytes each, unless one block row or depth
/// slice is bigger) that write `desc`'s data in `order`, laid out as `create_texture_with_data`
/// reads it.
pub fn openhl_pieces(desc: &TextureDescriptor<Option<&'static str>, &'static [TextureFormat]>, order: wgpu_types::TextureDataOrder, max_piece: usize) -> Vec<OpenhlPiece> {
    let block_size = desc.format.block_copy_size(None).unwrap_or(4);
    let (bw, bh) = desc.format.block_dimensions();
    let layers = desc.array_layer_count();
    let (outer, inner) = match order {
        wgpu_types::TextureDataOrder::LayerMajor => (layers, desc.mip_level_count),
        wgpu_types::TextureDataOrder::MipMajor => (desc.mip_level_count, layers),
    };
    let max_piece = max_piece.max(1);
    let mut out = Vec::new();
    let mut offset = 0usize;
    for o in 0..outer {
        for i in 0..inner {
            let (layer, mip) = match order {
                wgpu_types::TextureDataOrder::LayerMajor => (o, i),
                wgpu_types::TextureDataOrder::MipMajor => (i, o),
            };
            let Some(mut size) = desc.mip_level_size(mip) else { continue };
            let d3 = desc.dimension == wgpu_types::TextureDimension::D3;
            if !d3 {
                size.depth_or_array_layers = 1;
            }
            let phys = size.physical_size(desc.format);
            let (wb, hb) = (phys.width / bw, phys.height / bh);
            let bpr = wb * block_size;
            let slice = bpr as usize * hb as usize;
            let depth = size.depth_or_array_layers;
            let total = slice * depth as usize;
            if total <= max_piece {
                out.push(OpenhlPiece { mip, origin: [0, 0, if d3 { 0 } else { layer }], extent: [phys.width, phys.height, depth], offset, len: total, bytes_per_row: bpr, rows_per_image: hb });
            } else if d3 {
                let per = (max_piece / slice.max(1)).max(1) as u32;
                let mut z = 0;
                while z < depth {
                    let n = per.min(depth - z);
                    out.push(OpenhlPiece { mip, origin: [0, 0, z], extent: [phys.width, phys.height, n], offset: offset + z as usize * slice, len: n as usize * slice, bytes_per_row: bpr, rows_per_image: hb });
                    z += n;
                }
            } else {
                let per = (max_piece / (bpr as usize).max(1)).max(1) as u32;
                let mut y = 0;
                while y < hb {
                    let n = per.min(hb - y);
                    out.push(OpenhlPiece { mip, origin: [0, y * bh, layer], extent: [phys.width, n * bh, 1], offset: offset + y as usize * bpr as usize, len: n as usize * bpr as usize, bytes_per_row: bpr, rows_per_image: n });
                    y += n;
                }
            }
            offset += total;
        }
    }
    out
}

/// OpenHL patch (rc90): a chunked upload in progress: the texture, which data it is writing (the
/// queued `Image` keeps its `Vec` between frames; another one restarts), the pieces and the next.
struct OpenhlChunked {
    texture: Texture,
    data: (usize, usize),
    pieces: Vec<OpenhlPiece>,
    next: usize,
}

fn openhl_chunked() -> &'static std::sync::Mutex<std::collections::HashMap<AssetId<Image>, OpenhlChunked>> {
    static M: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<AssetId<Image>, OpenhlChunked>>> = std::sync::OnceLock::new();
    M.get_or_init(Default::default)
}

/// OpenHL patch (rc90): chunked uploads in progress (diagnostics).
pub fn openhl_chunked_in_progress() -> usize {
    openhl_chunked().lock().map_or(0, |m| m.len())
}

impl RenderAsset for GpuImage {
    type SourceAsset = Image;
    type Param = (
        SRes<RenderDevice>,
        SRes<RenderQueue>,
        SRes<DefaultImageSampler>,
        // OpenHL patch (rc90): the byte budget chunked uploads write within.
        SRes<crate::render_asset::RenderAssetBytesPerFrameLimiter>,
    );

    fn unload_asset(id: AssetId<Self::SourceAsset>, _: &mut SystemParamItem<Self::Param>) {
        // OpenHL patch (rc90): a removed image's unfinished chunked upload goes with it.
        if let Ok(mut m) = openhl_chunked().lock() {
            m.remove(&id);
        }
    }

    /// OpenHL patch: a deferred image modification writes into the previous texture (same view)
    /// instead of orphaning it in every material that bound it (see the trait constant).
    const KEEP_PREVIOUS_WHILE_PENDING: bool = true;

    #[inline]
    fn asset_usage(image: &Self::SourceAsset) -> RenderAssetUsages {
        image.asset_usage
    }

    fn take_gpu_data(
        source: &mut Self::SourceAsset,
        previous_gpu_asset: Option<&Self>,
    ) -> Result<Self::SourceAsset, AssetExtractionError> {
        let data = source.data.take();

        // check if this image originally had data and no longer does, that implies it
        // has already been extracted
        let valid_upload = data.is_some() || previous_gpu_asset.is_none_or(|prev| !prev.had_data);

        valid_upload
            .then(|| Self::SourceAsset {
                data,
                ..source.clone()
            })
            .ok_or(AssetExtractionError::AlreadyExtracted)
    }

    #[inline]
    fn byte_len(image: &Self::SourceAsset) -> Option<usize> {
        image.data.as_ref().map(Vec::len)
    }

    /// Converts the extracted image into a [`GpuImage`].
    fn prepare_asset(
        image: Self::SourceAsset,
        asset_id: AssetId<Self::SourceAsset>,
        (render_device, render_queue, default_sampler, bpf): &mut SystemParamItem<Self::Param>,
        previous_asset: Option<&Self>,
    ) -> Result<Self, PrepareAssetError<Self::SourceAsset>> {
        let had_data = image.data.is_some();
        // OpenHL patch (rc90): a big image without a previous texture to write into is written in
        // pieces inside the frame's byte budget (`openhl_image_chunk_bytes`).
        let reusable = previous_asset.is_some_and(|prev| prev.texture_descriptor == image.texture_descriptor && prev.texture_descriptor.usage.contains(TextureUsages::COPY_DST));
        let chunk = openhl_image_chunk_bytes();
        let mut chunked_texture = None;
        if chunk > 0
            && !reusable
            && let Some(max_bytes) = bpf.max_bytes
            && let Some(data) = image.data.as_ref()
            && data.len() > chunk
            && image.texture_descriptor.format.block_copy_size(None).is_some()
            && let Ok(mut map) = openhl_chunked().lock()
        {
            let key = (data.as_ptr() as usize, data.len());
            if map.get(&asset_id).is_none_or(|s| s.data != key) {
                let mut desc = image.texture_descriptor.clone();
                desc.usage |= TextureUsages::COPY_DST;
                let pieces = openhl_pieces(&image.texture_descriptor, image.data_order, chunk);
                map.insert(asset_id, OpenhlChunked { texture: render_device.create_texture(&desc), data: key, pieces, next: 0 });
            }
            let st = map.get_mut(&asset_id).expect("inserted above");
            let left = max_bytes.saturating_sub(bpf.bytes_written.load(core::sync::atomic::Ordering::Relaxed));
            let mut wrote = 0usize;
            while let Some(p) = st.pieces.get(st.next) {
                if wrote > 0 && wrote + p.len > left {
                    break;
                }
                render_queue.write_texture(
                    wgpu::TexelCopyTextureInfo { texture: &st.texture, mip_level: p.mip, origin: wgpu::Origin3d { x: p.origin[0], y: p.origin[1], z: p.origin[2] }, aspect: wgpu::TextureAspect::All },
                    &data[p.offset..p.offset + p.len],
                    TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(p.bytes_per_row), rows_per_image: Some(p.rows_per_image) },
                    Extent3d { width: p.extent[0], height: p.extent[1], depth_or_array_layers: p.extent[2] },
                );
                wrote += p.len;
                st.next += 1;
            }
            if st.next < st.pieces.len() {
                // Counted here; the last frame's pieces are counted by `prepare_assets` (the whole
                // image's length: the budget is spent for that frame).
                bpf.write_bytes(wrote);
                drop(map);
                return Err(PrepareAssetError::RetryNextUpdate(image));
            }
            chunked_texture = map.remove(&asset_id).map(|s| s.texture);
        }
        let texture = if let Some(t) = chunked_texture {
            t
        } else if let Some(prev) = previous_asset
            && prev.texture_descriptor == image.texture_descriptor
            && (!had_data
                || prev
                    .texture_descriptor
                    .usage
                    .contains(TextureUsages::COPY_DST))
            && let Some(block_bytes) = image.texture_descriptor.format.block_copy_size(None)
        {
            if let Some(ref data) = image.data {
                let (block_width, block_height) =
                    image.texture_descriptor.format.block_dimensions();

                // queue copy
                render_queue.write_texture(
                    prev.texture.as_image_copy(),
                    data,
                    TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(image.width() / block_width * block_bytes),
                        rows_per_image: Some(image.height() / block_height),
                    },
                    image.texture_descriptor.size,
                );
            }

            if !image.copy_on_resize {
                // TODO else could clear here? probably not necessary as textures without data are only useful as render
                // targets and will normally be overwritten immediately anyway
            }

            // reuse previous texture
            prev.texture.clone()
        } else if let Some(ref data) = image.data {
            render_device.create_texture_with_data(
                render_queue,
                &image.texture_descriptor,
                image.data_order,
                data,
            )
        } else {
            let new_texture = render_device.create_texture(&image.texture_descriptor);
            if image.copy_on_resize {
                if let Some(previous) = previous_asset {
                    let mut command_encoder =
                        render_device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("copy_image_on_resize"),
                        });
                    let copy_size = Extent3d {
                        width: image
                            .texture_descriptor
                            .size
                            .width
                            .min(previous.texture_descriptor.size.width),
                        height: image
                            .texture_descriptor
                            .size
                            .height
                            .min(previous.texture_descriptor.size.height),
                        depth_or_array_layers: image
                            .texture_descriptor
                            .size
                            .depth_or_array_layers
                            .min(previous.texture_descriptor.size.depth_or_array_layers),
                    };

                    command_encoder.copy_texture_to_texture(
                        previous.texture.as_image_copy(),
                        new_texture.as_image_copy(),
                        copy_size,
                    );
                    render_queue.submit([command_encoder.finish()]);
                } else {
                    warn!("No previous asset to copy from for image: {:?}", image);
                }
            }
            new_texture
        };

        let texture_view = if let Some(prev) = previous_asset.as_ref()
            && prev.texture_descriptor == image.texture_descriptor
            && prev
                .texture_descriptor
                .usage
                .contains(TextureUsages::COPY_DST)
            && prev.texture_view_descriptor == image.texture_view_descriptor
        {
            prev.texture_view.clone()
        } else {
            image
                .texture_view_descriptor
                .as_ref()
                .map(|desc| texture.create_view(desc))
                .unwrap_or_else(|| texture.create_view(&TextureViewDescriptor::default()))
        };
        let sampler = match image.sampler {
            ImageSampler::Default => (***default_sampler).clone(),
            ImageSampler::Descriptor(descriptor) => {
                render_device.create_sampler(&descriptor.as_wgpu())
            }
        };

        Ok(GpuImage {
            texture,
            texture_view,
            sampler,
            texture_descriptor: image.texture_descriptor,
            texture_view_descriptor: image.texture_view_descriptor,
            had_data,
        })
    }
}

impl GpuImage {
    /// Returns the aspect ratio (width / height) of a 2D image.
    #[inline]
    pub fn aspect_ratio(&self) -> AspectRatio {
        AspectRatio::try_from_pixels(
            self.texture_descriptor.size.width,
            self.texture_descriptor.size.height,
        )
        .expect(
            "Failed to calculate aspect ratio: Image dimensions must be positive, non-zero values",
        )
    }

    /// Returns the size of a 2D image.
    #[inline]
    pub fn size_2d(&self) -> UVec2 {
        UVec2::new(
            self.texture_descriptor.size.width,
            self.texture_descriptor.size.height,
        )
    }

    /// Gets the view format of this image.
    /// If the view format is not explicitly provided, falls back to the base image format
    #[inline]
    pub fn view_format(&self) -> TextureFormat {
        self.texture_view_descriptor
            .as_ref()
            .and_then(|view_desc| view_desc.format)
            .unwrap_or(self.texture_descriptor.format)
    }
}
