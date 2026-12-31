# Installs the released program, so nothing is compiled. The Release workflow puts this folder
# together with release.json in the branch `nix`.
{
  lib,
  stdenv,
  fetchurl,
  dpkg,
  autoPatchelfHook,
  libGL,
  libxcb,
  libxkbcommon,
  vulkan-loader,
  wayland,
}:
let
  release = lib.importJSON ./release.json;
in
stdenv.mkDerivation {
  pname = "dustterm";
  inherit (release) version;

  src = fetchurl {
    url = "https://github.com/cosmicDustOfLightLength/Dustterm/releases/download/v${release.version}/Dustterm-${release.version}-x64.deb";
    inherit (release) hash;
  };

  nativeBuildInputs = [
    autoPatchelfHook
    dpkg
  ];
  buildInputs = [
    libxcb
    libxkbcommon
    stdenv.cc.cc.lib
  ];
  # Opened while the program runs.
  runtimeDependencies = [
    libGL
    vulkan-loader
    wayland
  ];

  dontConfigure = true;
  dontBuild = true;
  dontStrip = true;

  installPhase = ''
    runHook preInstall
    cp -r usr $out
    runHook postInstall
  '';

  meta = {
    description = "SSH and serial terminal";
    homepage = "https://github.com/cosmicDustOfLightLength/Dustterm";
    license = lib.licenses.gpl3Plus;
    sourceProvenance = [ lib.sourceTypes.binaryNativeCode ];
    platforms = [ "x86_64-linux" ];
    mainProgram = "dustterm";
  };
}
