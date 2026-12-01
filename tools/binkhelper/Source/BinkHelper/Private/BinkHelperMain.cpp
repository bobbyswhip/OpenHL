// SPDX-License-Identifier: MIT
// Copyright (c) 2026 OpenHL contributors. See tools/binkhelper/LICENSE: the built program also
// links Unreal Engine code, which is Epic Games' and is used under the Unreal Engine EULA.
// OpenHL-rs binkhelper - a fixed-purpose Unreal Engine program that decodes ONE Bink 2 movie the
// player already owns into raw, open data for OpenHL-rs's own converter (tools/hlconv `video`):
//
//   binkhelper <in.bk2> <out dir> [--frames a..b] [--max-dim N] [--info]
//
// Output (in <out dir>):
//   info.json        dimensions, frame rate, frame count, colour matrix, audio tracks, what was written
//   video.yuv        the exported frames back to back, each: Y (w*h), Cr (cw*ch), Cb (cw*ch)[, A (w*h)]
//                    8-bit planes, cw = (w+1)/2, ch = (h+1)/2 (4:2:0), NOT converted to RGB
//   audio_<i>.wav    16-bit PCM, one per audio track in the file (only the exported frame range)
// stdout: one JSON object per line (progress / result). stderr: errors. Exit 0 ok, 1 failure, 2 usage.
//
// Deliberately narrow: no encoding, no authoring, no general Bink API surface (see README.md, licence).

#include "CoreMinimal.h"
#include "Modules/ModuleManager.h"
#include "HAL/FileManager.h"
#include "HAL/PlatformTime.h"
#include "HAL/PlatformFileManager.h"
#include "GenericPlatform/GenericPlatformFile.h"

#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>
#include <malloc.h>

#include "BinkDecl.h"

// Monolithic Game-target boilerplate (project name, target name, module registration). The Launch
// module (engine loop) is not linked: this module is the launch module and provides main itself.
IMPLEMENT_PRIMARY_GAME_MODULE(FDefaultGameModuleImpl, BinkHelper, "BinkHelper");

// The Bink library leaves its OS file layer to the integration (the plugin supplies these four
// through Unreal's platform file API; this is our own implementation of the same contract).
// Names arrive as UTF-8.
RADDEFFUNC S32 RADLINK binkdefopen(UINTa* user_data, const char* fn, U64* optional_out_file_size)
{
	IFileHandle* Handle = FPlatformFileManager::Get().GetPlatformFile().OpenRead(UTF8_TO_TCHAR(fn));
	user_data[0] = (UINTa)Handle;
	if (!Handle) return 0;
	if (optional_out_file_size) *optional_out_file_size = (U64)Handle->Size();
	return 1;
}

RADDEFFUNC U64 RADLINK binkdefread(UINTa* user_data, void* dest, U64 bytes)
{
	IFileHandle* Handle = (IFileHandle*)user_data[0];
	if (!Handle) return 0;
	const int64 Before = Handle->Tell();
	if (!Handle->Read((uint8*)dest, (int64)bytes))
	{
		// Short read at end of file: report what was actually available.
		const int64 Avail = FMath::Max<int64>(0, Handle->Size() - Before);
		Handle->Seek(Before);
		if (Avail > 0 && Avail < (int64)bytes && Handle->Read((uint8*)dest, Avail)) return (U64)Avail;
		return 0;
	}
	return bytes;
}

RADDEFFUNC void RADLINK binkdefseek(UINTa* user_data, U64 pos)
{
	if (IFileHandle* Handle = (IFileHandle*)user_data[0]) Handle->Seek((int64)pos);
}

RADDEFFUNC void RADLINK binkdefclose(UINTa* user_data)
{
	delete (IFileHandle*)user_data[0];
	user_data[0] = 0;
}

namespace
{
	int Usage()
	{
		fprintf(stderr, "usage: binkhelper <in.bk2> <out dir> [--frames a..b] [--max-dim N] [--info]\n"
			"  --frames a..b  0-based half-open frame range (a.. = to the end)\n"
			"  --max-dim N    box-downscale by an integer factor so max(w,h) <= N\n"
			"  --info         write info.json only (no decode)\n");
		return 2;
	}

	// Arguments as UTF-8 (the Bink file layer above takes UTF-8 names).
	std::string Narrow(const TCHAR* s) { return std::string(TCHAR_TO_UTF8(s)); }

	FILE* OpenW(const std::string& path)
	{
		FILE* f = nullptr;
		if (_wfopen_s(&f, *FString(UTF8_TO_TCHAR(path.c_str())), L"wb") != 0) return nullptr;
		return f;
	}

	std::string JsonStr(const std::string& s)
	{
		std::string o = "\"";
		for (char c : s)
		{
			if (c == '"' || c == '\\') { o += '\\'; o += c; }
			else if ((unsigned char)c < 0x20) { char b[8]; snprintf(b, sizeof b, "\\u%04x", c); o += b; }
			else o += c;
		}
		return o + "\"";
	}

	struct Wav
	{
		FILE* F = nullptr;
		U32 Freq = 0, Chans = 0;
		U64 Bytes = 0;

		bool Open(const std::string& path, U32 freq, U32 chans)
		{
			Freq = freq; Chans = chans;
			F = OpenW(path);
			if (!F) return false;
			U8 hdr[44] = {};
			fwrite(hdr, 1, sizeof hdr, F); // patched in Close()
			return true;
		}

		void Write(const void* d, U32 n)
		{
			if (F && n) { fwrite(d, 1, n, F); Bytes += n; }
		}

		void Close()
		{
			if (!F) return;
			auto le32 = [](U8* p, U32 v) { p[0] = (U8)v; p[1] = (U8)(v >> 8); p[2] = (U8)(v >> 16); p[3] = (U8)(v >> 24); };
			auto le16 = [](U8* p, U32 v) { p[0] = (U8)v; p[1] = (U8)(v >> 8); };
			U8 h[44];
			memcpy(h, "RIFF", 4); le32(h + 4, (U32)(36 + Bytes)); memcpy(h + 8, "WAVE", 4);
			memcpy(h + 12, "fmt ", 4); le32(h + 16, 16); le16(h + 20, 1); le16(h + 22, Chans);
			le32(h + 24, Freq); le32(h + 28, Freq * Chans * 2); le16(h + 32, Chans * 2); le16(h + 34, 16);
			memcpy(h + 36, "data", 4); le32(h + 40, (U32)Bytes);
			fseek(F, 0, SEEK_SET);
			fwrite(h, 1, sizeof h, F);
			fclose(F);
			F = nullptr;
		}
	};

	// Box-average k x k blocks of an 8-bit plane (source w x h, pitch) into dst (dw x dh, tight).
	void BoxDown(const U8* src, U32 pitch, U32 w, U32 h, U8* dst, U32 dw, U32 dh, U32 k)
	{
		for (U32 y = 0; y < dh; ++y)
		{
			for (U32 x = 0; x < dw; ++x)
			{
				U32 sum = 0;
				for (U32 j = 0; j < k; ++j)
				{
					const U8* row = src + (size_t)FMath::Min(y * k + j, h - 1) * pitch;
					for (U32 i = 0; i < k; ++i) sum += row[FMath::Min(x * k + i, w - 1)];
				}
				dst[(size_t)y * dw + x] = (U8)((sum + k * k / 2) / (k * k));
			}
		}
	}

	struct Track
	{
		U32 Index = 0, Id = 0, Freq = 0, Chans = 0;
		BH_TRACK* T = nullptr;
		Wav Out;
		std::vector<U8> Buf;
	};
}

INT32_MAIN_INT32_ARGC_TCHAR_ARGV()
{
	std::vector<std::string> pos;
	U32 first = 0, last = 0xFFFFFFFFu, maxDim = 0;
	bool infoOnly = false;
	for (int i = 1; i < ArgC; ++i)
	{
		const std::string a = Narrow(ArgV[i]);
		if (a == "--frames" && i + 1 < ArgC)
		{
			const std::string r = Narrow(ArgV[++i]);
			const size_t dots = r.find("..");
			if (dots == std::string::npos) return Usage();
			first = (U32)strtoul(r.substr(0, dots).c_str(), nullptr, 10);
			const std::string e = r.substr(dots + 2);
			if (!e.empty()) last = (U32)strtoul(e.c_str(), nullptr, 10);
		}
		else if (a == "--max-dim" && i + 1 < ArgC) maxDim = (U32)strtoul(Narrow(ArgV[++i]).c_str(), nullptr, 10);
		else if (a == "--info") infoOnly = true;
		else if (a.rfind("--", 0) == 0) return Usage();
		else pos.push_back(a);
	}
	if (pos.size() != 2) return Usage();
	const std::string in = pos[0];
	std::string out = pos[1];
	if (!out.empty() && out.back() != '\\' && out.back() != '/') out += '\\';
	IFileManager::Get().MakeDirectory(UTF8_TO_TCHAR(out.c_str()), true);

	const double t0 = FPlatformTime::Seconds();

	// No playback tracks: no sound device is ever opened; audio is pulled per track below.
	BH_OPEN_OPTIONS boo = {};
	HBINK bink = BinkOpenWithOptions(in.c_str(), &boo, BH_BINKSNDTRACK | BH_BINKNOSKIP | BH_BINKALPHA | BH_BINKNOFRAMEBUFFERS);
	if (!bink)
	{
		fprintf(stderr, "binkhelper: cannot open %s: %s\n", in.c_str(), BinkGetError());
		return 1;
	}
	if (bink->OpenFlags & BH_BINKHDR)
	{
		fprintf(stderr, "binkhelper: HDR (ICtCp) Bink files are not supported\n");
		BinkClose(bink);
		return 1;
	}

	const U32 W = bink->Width, H = bink->Height, frames = bink->Frames;
	const U32 fpsNum = bink->FrameRate, fpsDen = FMath::Max(1u, (U32)bink->FrameRateDiv);
	const bool alpha = (bink->OpenFlags & BH_BINKALPHA) != 0;
	F32 cs[16];
	memcpy(cs, BhColorSpace(bink), sizeof cs);
	if (last > frames) last = frames;
	if (first > last) first = last;
	const U32 k = maxDim ? FMath::Max(1u, (FMath::Max(W, H) + maxDim - 1) / maxDim) : 1u;
	const U32 ow = FMath::Max(1u, W / k), oh = FMath::Max(1u, H / k);
	const U32 ocw = (ow + 1) / 2, och = (oh + 1) / 2;

	std::vector<Track> tracks;
	for (S32 t = 0; t < bink->NumTracks; ++t)
	{
		BH_TRACK* bt = BinkOpenTrack(bink, (U32)t);
		if (!bt) continue;
		Track tr;
		tr.Index = (U32)t;
		tr.Id = BinkGetTrackID(bink, (U32)t);
		tr.Freq = bt->Frequency;
		tr.Chans = bt->Channels;
		tr.T = bt;
		tr.Buf.resize(bt->MaxSize);
		tracks.push_back(std::move(tr));
	}

	U32 written = 0;
	bool readError = false;
	if (!infoOnly)
	{
		for (Track& tr : tracks)
		{
			char name[64];
			snprintf(name, sizeof name, "audio_%u.wav", (unsigned)tr.Index);
			if (!tr.Out.Open(out + name, tr.Freq, tr.Chans))
			{
				fprintf(stderr, "binkhelper: cannot write %s%s\n", out.c_str(), name);
				return 1;
			}
		}

		BH_FRAMEBUFFERS fb = {};
		BinkGetFrameBuffersInfo(bink, &fb);
		std::vector<void*> allocs;
		auto alloc = [&](BH_PLANE& p, U32 pw, U32 ph)
		{
			if (!p.Allocate || !pw || !ph) { p.Buffer = nullptr; p.BufferPitch = 0; return; }
			p.Buffer = _aligned_malloc((size_t)pw * ph, 64);
			memset(p.Buffer, 0, (size_t)pw * ph);
			p.BufferPitch = pw;
			allocs.push_back(p.Buffer);
		};
		for (S32 i = 0; i < fb.TotalFrames; ++i)
		{
			alloc(fb.Frames[i].Y, fb.YABufferWidth, fb.YABufferHeight);
			alloc(fb.Frames[i].cR, fb.cRcBBufferWidth, fb.cRcBBufferHeight);
			alloc(fb.Frames[i].cB, fb.cRcBBufferWidth, fb.cRcBBufferHeight);
			alloc(fb.Frames[i].A, fb.YABufferWidth, fb.YABufferHeight);
			alloc(fb.Frames[i].H, 0, 0);
		}
		BinkRegisterFrameBuffers(bink, &fb);

		FILE* yuv = OpenW(out + "video.yuv");
		if (!yuv) { fprintf(stderr, "binkhelper: cannot write %svideo.yuv\n", out.c_str()); return 1; }
		std::vector<U8> ybuf((size_t)ow * oh), cbuf((size_t)ocw * och);
		const U32 srcCw = (W + 1) / 2, srcCh = (H + 1) / 2;

		for (U32 f = 0; f < last; ++f)
		{
			BinkDoFrame(bink);
			if (bink->ReadError)
			{
				fprintf(stderr, "binkhelper: read error at frame %u\n", (unsigned)f);
				readError = true;
				break;
			}
			if (f >= first)
			{
				for (Track& tr : tracks)
				{
					const U32 n = BinkGetTrackData(tr.T, tr.Buf.data(), (U32)tr.Buf.size());
					tr.Out.Write(tr.Buf.data(), n);
				}
				const BH_PLANESET& ps = fb.Frames[fb.FrameNum];
				auto emit = [&](const BH_PLANE& p, U32 sw, U32 sh, U32 dw, U32 dh, std::vector<U8>& tmp)
				{
					if (k == 1)
					{
						for (U32 y = 0; y < dh; ++y) fwrite((const U8*)p.Buffer + (size_t)y * p.BufferPitch, 1, dw, yuv);
						return;
					}
					BoxDown((const U8*)p.Buffer, p.BufferPitch, sw, sh, tmp.data(), dw, dh, k);
					fwrite(tmp.data(), 1, (size_t)dw * dh, yuv);
				};
				emit(ps.Y, W, H, ow, oh, ybuf);
				emit(ps.cR, srcCw, srcCh, ocw, och, cbuf);
				emit(ps.cB, srcCw, srcCh, ocw, och, cbuf);
				if (alpha) emit(ps.A, W, H, ow, oh, ybuf);
				++written;
				if ((written % 250) == 0)
				{
					printf("{\"progress\":%u,\"of\":%u}\n", (unsigned)written, (unsigned)(last - first));
					fflush(stdout);
				}
			}
			BinkNextFrame(bink);
		}
		fclose(yuv);
		for (Track& tr : tracks) tr.Out.Close();
		for (Track& tr : tracks) { BinkCloseTrack(tr.T); tr.T = nullptr; }
		BinkClose(bink);
		bink = nullptr;
		for (void* p : allocs) _aligned_free(p);
	}
	else
	{
		for (Track& tr : tracks) BinkCloseTrack(tr.T);
		BinkClose(bink);
		bink = nullptr;
	}

	// info.json
	char b[1024];
	std::string j = "{\n";
	snprintf(b, sizeof b,
		"  \"format\": \"openhl-binkhelper/1\",\n  \"source\": %s,\n  \"width\": %u,\n  \"height\": %u,\n  \"frames\": %u,\n"
		"  \"fps_num\": %u,\n  \"fps_den\": %u,\n  \"fps\": %.6f,\n  \"duration_s\": %.6f,\n  \"alpha\": %s,\n",
		JsonStr(in).c_str(), (unsigned)W, (unsigned)H, (unsigned)frames, (unsigned)fpsNum, (unsigned)fpsDen,
		(double)fpsNum / fpsDen, (double)frames * fpsDen / FMath::Max(1u, fpsNum), alpha ? "true" : "false");
	j += b;
	j += "  \"colorspace\": [";
	for (int i = 0; i < 16; ++i) { snprintf(b, sizeof b, "%s%.9g", i ? ", " : "", (double)cs[i]); j += b; }
	j += "],\n  \"audio\": [";
	for (size_t i = 0; i < tracks.size(); ++i)
	{
		const Track& tr = tracks[i];
		const U64 samples = tr.Chans ? tr.Out.Bytes / (2ull * tr.Chans) : 0;
		snprintf(b, sizeof b, "%s\n    {\"index\": %u, \"id\": %u, \"rate\": %u, \"channels\": %u, \"file\": %s, \"samples\": %llu, \"duration_s\": %.6f}",
			i ? "," : "", (unsigned)tr.Index, (unsigned)tr.Id, (unsigned)tr.Freq, (unsigned)tr.Chans,
			infoOnly ? "null" : JsonStr("audio_" + std::to_string(tr.Index) + ".wav").c_str(),
			(unsigned long long)samples, tr.Freq ? (double)samples / tr.Freq : 0.0);
		j += b;
	}
	j += tracks.empty() ? "],\n" : "\n  ],\n";
	if (infoOnly)
	{
		j += "  \"video\": null\n}\n";
	}
	else
	{
		snprintf(b, sizeof b,
			"  \"video\": {\"file\": \"video.yuv\", \"layout\": \"planar Y,Cr,Cb%s per frame; chroma (w+1)/2 x (h+1)/2\", "
			"\"width\": %u, \"height\": %u, \"chroma_width\": %u, \"chroma_height\": %u, \"scale\": %u, "
			"\"first_frame\": %u, \"frame_count\": %u, \"frame_bytes\": %llu, \"read_error\": %s}\n}\n",
			alpha ? ",A" : "", (unsigned)ow, (unsigned)oh, (unsigned)ocw, (unsigned)och, (unsigned)k, (unsigned)first, (unsigned)written,
			(unsigned long long)((size_t)ow * oh * (alpha ? 2 : 1) + 2ull * ocw * och), readError ? "true" : "false");
		j += b;
	}
	FILE* jf = OpenW(out + "info.json");
	if (!jf) { fprintf(stderr, "binkhelper: cannot write %sinfo.json\n", out.c_str()); return 1; }
	fwrite(j.data(), 1, j.size(), jf);
	fclose(jf);

	printf("{\"ok\":true,\"frames\":%u,\"written\":%u,\"seconds\":%.2f}\n", (unsigned)frames, (unsigned)written, FPlatformTime::Seconds() - t0);
	fflush(stdout);
	return readError ? 1 : 0;
}
