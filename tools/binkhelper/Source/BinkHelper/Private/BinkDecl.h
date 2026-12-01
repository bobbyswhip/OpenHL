// SPDX-License-Identifier: MIT
// Copyright (c) 2026 OpenHL contributors. See tools/binkhelper/LICENSE: the built program also
// links Unreal Engine code, which is Epic Games' and is used under the Unreal Engine EULA.
// OpenHL-rs binkhelper: our declarations for the classic Bink decode entry points that the
// Unreal Engine's BinkMedia plugin library (Engine/Plugins/Media/BinkMedia/Source/BinkMediaPlayerSDK/
// lib/BinkUnrealWin64.lib) exports but that its public header `binktiny.h` does not declare.
//
// Nothing here is copied engine source: these are only the prototypes/struct layouts our code calls,
// written against the library's exported symbols (see README.md "API" for how they were verified).
// `binktiny.h` / `egttypes.h` are included in place from the engine install (never copied).

#pragma once

#include "egttypes.h"
#include "binktiny.h" // struct BINK prefix (Width..NumTracks), BinkClose, BinkGetError, BINKHL*

RADDEFSTART

// Open flags (values from the library's documented flag set).
#define BH_BINKSNDTRACK       0x00004000u // use BH_OPEN_OPTIONS::TotTracks/TrackNums for playback tracks
#define BH_BINKNOSKIP         0x00080000u // never skip frames
#define BH_BINKALPHA          0x00100000u // decode alpha plane if the file has one
#define BH_BINKNOFRAMEBUFFERS 0x00000400u // caller registers the frame buffers
#define BH_BINKHDR            0x00000004u // file is HDR (ICtCp) - not supported by this helper

struct BH_PLANE
{
	void* Buffer;
	S32 Allocate;
	U32 BufferPitch;
};

struct BH_PLANESET
{
	BH_PLANE Y, cR, cB, A, H;
};

struct BH_FRAMEBUFFERS
{
	S32 TotalFrames;
	U32 YABufferWidth;
	U32 YABufferHeight;
	U32 cRcBBufferWidth;
	U32 cRcBBufferHeight;
	U32 FrameNum; // index (0..TotalFrames-1) of the most recently decoded frame
	BH_PLANESET Frames[3];
};

struct BH_TRACK
{
	U32 Frequency;
	U32 Channels;
	U32 MaxSize;
	// (library-private fields follow; we only read the three above)
};

struct BH_OPEN_OPTIONS
{
	U64 FileOffset;
	S64 IOBufferSize;
	S32 ForceRate;
	S32 ForceRateDiv;
	S32 Simulate;
	U32 TotTracks;
	U32* TrackNums;
	void* UserOpen;
};

RADEXPFUNC HBINK RADEXPLINK BinkOpenWithOptions(char const* name, BH_OPEN_OPTIONS const* boo, U32 flags);
RADEXPFUNC void RADEXPLINK BinkGetFrameBuffersInfo(HBINK bink, BH_FRAMEBUFFERS* fbset);
RADEXPFUNC void RADEXPLINK BinkRegisterFrameBuffers(HBINK bink, BH_FRAMEBUFFERS* fbset);
RADEXPFUNC S32 RADEXPLINK BinkDoFrame(HBINK bnk);
RADEXPFUNC void RADEXPLINK BinkNextFrame(HBINK bnk);
RADEXPFUNC BH_TRACK* RADEXPLINK BinkOpenTrack(HBINK bnk, U32 trackindex);
RADEXPFUNC void RADEXPLINK BinkCloseTrack(BH_TRACK* bnkt);
RADEXPFUNC U32 RADEXPLINK BinkGetTrackData(BH_TRACK* bnkt, void* dest, U32 destlen);
RADEXPFUNC U32 RADEXPLINK BinkGetTrackID(HBINK bnk, U32 trackindex);
RADEXPFUNC void RADEXPLINK BinkFreeGlobals(void);

RADDEFEND

// In the library's full BINK struct, after the fields binktiny.h shows (60 bytes) come
// opt_bytes, soundon, videoon, needio, closing (5 x 4 bytes), then F32 ColorSpace[16]:
// the 4x4 YCrCb->RGB matrix the plugin's shader applies as
//   rgb = y*cs[12..15] + cr*cs[0..3] + cb*cs[4..7] + cs[8..11]   (y/cr/cb in 0..1).
static constexpr int BH_COLORSPACE_OFFSET = 80;
static_assert(sizeof(BINK) == 60, "binktiny.h BINK prefix changed; re-verify BH_COLORSPACE_OFFSET");
inline const F32* BhColorSpace(HBINK b) { return reinterpret_cast<const F32*>(reinterpret_cast<const U8*>(b) + BH_COLORSPACE_OFFSET); }
