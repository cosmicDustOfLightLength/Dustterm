# Packs the files that package.sh has prepared; nothing is compiled here.
%global debug_package %{nil}
%global __os_install_post %{nil}
%global _build_id_links none

Name: dustterm
Version: %{program_version}
Release: 1
Summary: SSH and serial terminal
License: GPL-3.0-or-later
URL: https://github.com/cosmicDustOfLightLength/Dustterm
# Opened while the program runs, so rpm does not find them by itself.
Requires: libEGL.so.1()(64bit)
Requires: libvulkan.so.1()(64bit)
Requires: libwayland-client.so.0()(64bit)
Requires: libwayland-egl.so.1()(64bit)
Recommends: mesa-vulkan-drivers

%description
Dustterm is a terminal for SSH, serial ports, containers and Android phones,
with SFTP, port forwarding and an encrypted store for passwords.

%install
cp -a %{files_root}/. %{buildroot}/

%files
/usr/bin/dustterm
/usr/share/applications/dustterm.desktop
/usr/share/icons/hicolor/*/apps/dustterm.*
%doc /usr/share/doc/dustterm
