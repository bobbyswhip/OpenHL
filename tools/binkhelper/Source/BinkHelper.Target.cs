// SPDX-License-Identifier: MIT
// Copyright (c) 2026 OpenHL contributors. See tools/binkhelper/LICENSE: the built program also
// links Unreal Engine code, which is Epic Games' and is used under the Unreal Engine EULA.
// OpenHL-rs binkhelper target.
//
// Launcher (installed) engines refuse TargetType.Program ("Program targets are not currently supported
// from this engine distribution") and unique build environments, so this is a Game target in the
// shared (precompiled UnrealGame) environment - but its launch module is our own console module,
// so only Core (+ what Core needs) and the Bink decode library are linked; no Engine/renderer/Slate.

using UnrealBuildTool;

[SupportedPlatforms("Win64")]
public class BinkHelperTarget : TargetRules
{
	public BinkHelperTarget(TargetInfo Target) : base(Target)
	{
		Type = TargetType.Game;
		IncludeOrderVersion = EngineIncludeOrderVersion.Latest;
		DefaultBuildSettings = BuildSettingsVersion.Latest;
		LaunchModuleName = "BinkHelper";
		bIsBuildingConsoleApplication = true;
	}
}
