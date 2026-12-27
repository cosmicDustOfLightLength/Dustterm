# NixOS: `nix-shell` in this folder, then `cargo build --release -p dustterm-desktop`.
# Start the program from the same shell, it needs LD_LIBRARY_PATH from here.
{ pkgs ? import <nixpkgs> { } }:
let
  libs = with pkgs; [
    fontconfig
    freetype
    libglvnd
    libxkbcommon
    udev
    vulkan-loader
    wayland
    xorg.libX11
    xorg.libxcb
  ];
in
pkgs.mkShell {
  nativeBuildInputs = with pkgs; [ cmake pkg-config rustup ];
  buildInputs = libs;
  LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath libs;
}
