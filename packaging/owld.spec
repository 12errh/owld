Name:           owld
Version:        0.3.0
Release:        1%{?dist}
Summary:        Low-resource live wallpaper engine for Wayland
License:        GPL-3.0-or-later
URL:            https://github.com/12errh/owld
Source0:        %{url}/archive/v%{version}/%{name}-%{version}.tar.gz

BuildRequires:  cargo rust
Requires:       wayland-libs-client

%description
OWLD presents static images, animated images and video as Wayland layer-shell
wallpapers with GPU transitions and a resource governor.

%prep
%autosetup

%build
cargo build --release --locked

%install
install -Dm755 target/release/owld %{buildroot}%{_bindir}/owld
install -Dm755 target/release/owlctl %{buildroot}%{_bindir}/owlctl
install -Dm644 packaging/systemd/owld.service \
  %{buildroot}%{_userunitdir}/owld.service

%files
%{_bindir}/owld
%{_bindir}/owlctl
%{_userunitdir}/owld.service

%changelog
* Thu Nov 27 2026 OWLD contributors - 0.3.0-1
- Initial packaging.
