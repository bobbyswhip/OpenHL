// SPDX-License-Identifier: MIT
// Copyright (c) 2026 OpenHL contributors. See tools/binkhelper/LICENSE: the built program also
// links Unreal Engine code, which is Epic Games' and is used under the Unreal Engine EULA.
// OpenHL-rs binkhelper module: Core + the engine's BinkMedia SDK library (linked in place from the
// engine install; nothing is copied into this repo).

using System.IO;
using UnrealBuildTool;

public class BinkHelper : ModuleRules
{
	public BinkHelper(ReadOnlyTargetRules Target) : base(Target)
	{
		PrivateDependencyModuleNames.Add("Core");

		// The BinkMediaPlayerSDK module itself drags in Engine/RHI/MoviePlayer; we only need its static
		// decode library and headers, exactly as that module's own rules add them.
		string Sdk = Path.Combine(EngineDirectory, "Plugins", "Media", "BinkMedia", "Source", "BinkMediaPlayerSDK");
		PublicSystemIncludePaths.Add(Path.Combine(Sdk, "include"));
		PublicAdditionalLibraries.Add(Path.Combine(Sdk, "lib", "BinkUnrealWin64.lib"));
		PublicDefinitions.Add("BUILDING_FOR_UNREAL_ONLY=1");
		PublicDefinitions.Add("__RADNOEXPORTS__=1");
		PublicDefinitions.Add("__RADINSTATICLIB__=1");
		PublicSystemLibraries.AddRange(new string[] { "winmm.lib", "ole32.lib" });
	}
}
