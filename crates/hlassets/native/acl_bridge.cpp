// OpenHL: the ACL (Animation Compression Library, MIT) decompression path that Hogwarts
// Legacy's ACL-compressed AnimSequences need, behind a tiny C ABI for crates/hlassets
// (src/decode/acl.rs). Header-only ACL 2.1 + RTM live in native/acl/includes (vendored,
// licences in native/acl/LICENSE-*). The behaviour mirrors UE's ACL plugin / CUE4Parse-Natives
// (Apache-2.0): default sub-tracks take the bind pose when the clip's default scale is 1,
// identity (and the header's default scale) when it is 0 (additive clips); every sample is
// taken at `index / sample_rate` clamped to the duration, nearest-sample rounding.

#include <acl/core/ansi_allocator.h>
#include <acl/core/compressed_tracks.h>
#include <acl/decompression/decompress.h>

#include <cstdint>
#include <cstring>

namespace
{
    struct Xform
    {
        float rot[4];
        float trans[3];
        float scale[3];
    };

    template<bool UseBindPose>
    struct PoseWriter final : public acl::track_writer
    {
        const Xform* bind;       // bind pose per track (already remapped by the caller)
        Xform* out;              // [track * num_samples + sample]
        uint32_t num_samples;
        uint32_t sample;

        static constexpr acl::default_sub_track_mode get_default_rotation_mode() { return UseBindPose ? acl::default_sub_track_mode::variable : acl::default_sub_track_mode::constant; }
        static constexpr acl::default_sub_track_mode get_default_translation_mode() { return UseBindPose ? acl::default_sub_track_mode::variable : acl::default_sub_track_mode::constant; }
        static constexpr acl::default_sub_track_mode get_default_scale_mode() { return UseBindPose ? acl::default_sub_track_mode::variable : acl::default_sub_track_mode::legacy; }

        RTM_FORCE_INLINE rtm::quatf RTM_SIMD_CALL get_variable_default_rotation(uint32_t t) const { const float* q = bind[t].rot; return rtm::quat_set(q[0], q[1], q[2], q[3]); }
        RTM_FORCE_INLINE rtm::vector4f RTM_SIMD_CALL get_variable_default_translation(uint32_t t) const { const float* v = bind[t].trans; return rtm::vector_set(v[0], v[1], v[2]); }
        RTM_FORCE_INLINE rtm::vector4f RTM_SIMD_CALL get_variable_default_scale(uint32_t t) const { const float* v = bind[t].scale; return rtm::vector_set(v[0], v[1], v[2]); }

        RTM_FORCE_INLINE void RTM_SIMD_CALL write_rotation(uint32_t t, rtm::quatf_arg0 q) { rtm::quat_store(q, out[t * num_samples + sample].rot); }
        RTM_FORCE_INLINE void RTM_SIMD_CALL write_translation(uint32_t t, rtm::vector4f_arg0 v) { rtm::vector_store3(v, out[t * num_samples + sample].trans); }
        RTM_FORCE_INLINE void RTM_SIMD_CALL write_scale(uint32_t t, rtm::vector4f_arg0 v) { rtm::vector_store3(v, out[t * num_samples + sample].scale); }
    };

    struct FloatWriter final : public acl::track_writer
    {
        float* out;
        uint32_t num_samples;
        uint32_t sample;
        RTM_FORCE_INLINE void RTM_SIMD_CALL write_float1(uint32_t t, rtm::scalarf_arg0 v) { out[t * num_samples + sample] = rtm::scalar_cast(v); }
    };

    using Context = acl::decompression_context<acl::decompression_settings>;

    template<bool UseBindPose>
    void decode_pose(const acl::compressed_tracks& tracks, const Xform* bind, Xform* out)
    {
        const uint32_t n = tracks.get_num_samples_per_track();
        const float rate = tracks.get_sample_rate();
        const float duration = tracks.get_finite_duration();
        Context ctx;
        ctx.initialize(tracks);
        PoseWriter<UseBindPose> w;
        w.bind = bind;
        w.out = out;
        w.num_samples = n;
        for (uint32_t i = 0; i < n; ++i)
        {
            const float t = rtm::scalar_min(float(i) / rate, duration);
            ctx.seek(t, acl::sample_rounding_policy::nearest);
            w.sample = i;
            ctx.decompress_tracks(w);
        }
    }
}

extern "C"
{
    // 0 when `buf` (16-byte aligned) holds valid compressed tracks; else an error code.
    int32_t openhl_acl_check(const void* buf, uint32_t len)
    {
        if (buf == nullptr || len < 32 || (reinterpret_cast<uintptr_t>(buf) & 15) != 0)
            return 1;
        const acl::compressed_tracks* tracks = acl::make_compressed_tracks(buf);
        if (tracks == nullptr)
            return 2;
        if (tracks->get_size() > len)
            return 3;
        if (tracks->is_valid(false).any())
            return 4;
        return 0;
    }

    // Header fields: track type (12 = qvvf transforms, 0 = float1 curves), track count,
    // samples per track, sample rate, finite duration, version, default scale (qvvf only).
    void openhl_acl_info(const void* buf, uint32_t* track_type, uint32_t* num_tracks, uint32_t* num_samples, float* sample_rate, float* duration, uint32_t* version, int32_t* default_scale)
    {
        const acl::compressed_tracks* tracks = acl::make_compressed_tracks(buf);
        *track_type = uint32_t(tracks->get_track_type());
        *num_tracks = tracks->get_num_tracks();
        *num_samples = tracks->get_num_samples_per_track();
        *sample_rate = tracks->get_sample_rate();
        *duration = tracks->get_finite_duration();
        *version = uint32_t(tracks->get_version());
        *default_scale = tracks->get_track_type() == acl::track_type8::qvvf ? tracks->get_default_scale() : -1;
    }

    // ACL 2.0 streams carry no default scale: UE's plugin meant 1, or 0 for additive clips.
    void openhl_acl_set_default_scale(void* buf, uint32_t scale)
    {
        uint8_t* p = static_cast<uint8_t*>(buf) + sizeof(acl::acl_impl::raw_buffer_header);
        reinterpret_cast<acl::acl_impl::tracks_header*>(p)->set_default_scale(scale);
    }

    // Every transform track at every sample: `out` = num_tracks * num_samples records of
    // 10 floats (rotation xyzw, translation xyz, scale xyz); `bind` = num_tracks records.
    void openhl_acl_decode_pose(const void* buf, const float* bind, float* out)
    {
        const acl::compressed_tracks* tracks = acl::make_compressed_tracks(buf);
        const Xform* b = reinterpret_cast<const Xform*>(bind);
        Xform* o = reinterpret_cast<Xform*>(out);
        if (tracks->get_default_scale() != 0)
            decode_pose<true>(*tracks, b, o);
        else
            decode_pose<false>(*tracks, b, o);
    }

    // Every scalar (float1) track at every sample: `out` = num_tracks * num_samples floats.
    void openhl_acl_decode_floats(const void* buf, float* out)
    {
        const acl::compressed_tracks* tracks = acl::make_compressed_tracks(buf);
        const uint32_t n = tracks->get_num_samples_per_track();
        const float rate = tracks->get_sample_rate();
        const float duration = tracks->get_finite_duration();
        Context ctx;
        ctx.initialize(*tracks);
        FloatWriter w;
        w.out = out;
        w.num_samples = n;
        for (uint32_t i = 0; i < n; ++i)
        {
            const float t = rtm::scalar_min(float(i) / rate, duration);
            ctx.seek(t, acl::sample_rounding_policy::nearest);
            w.sample = i;
            ctx.decompress_tracks(w);
        }
    }
}
