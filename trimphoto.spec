%define debug_package %{nil}

%define mybuildnumber %{?build_number}%{?!build_number:1}

Name:           trimphoto
Version:        0.2.1
Release:        %{mybuildnumber}%{?dist}
Summary:        Single-window GTK4 image utility for quick resizes, rotations and converts

License:        GPL-3.0-or-later
URL:            https://github.com/Rudd-O/trimphoto
Source0:        https://github.com/Rudd-O/%{name}/archive/%{version}.tar.gz#/%{name}-%{version}.tar.gz

BuildRequires:  cargo-rpm-macros >= 24
BuildRequires:  gtk4-devel
BuildRequires:  libadwaita-devel
# Color management (SPEC §11 exception): the vendored vendor/lcms2 bindings
# link the system Little CMS 2; cargo2rpm cannot see a pkg-config dependency
# of a path-dependency crate's build script, so it is stated here. The runtime
# library requirement is auto-generated from the linked soname.
BuildRequires:  pkgconfig(lcms2)

%description
TrimPhoto is a small single-window GTK4 / libadwaita image utility. Open an
image from the command line, preview it full-window, and apply resize,
rotate/flip and convert operations from a left utility pane. Every change is
previewed in real time in memory; nothing is written to disk until you save.

%prep
%autosetup -n %{name}-%{version}
%cargo_prep

%generate_buildrequires
%cargo_generate_buildrequires

%build
%cargo_build

%install
%cargo_install
# trimphoto is an application, not a -devel crate. The cargo-install macro
# vendors the crate source into the cargo registry for dependent crates; an app
# RPM must not ship that, so drop it before the files check.
rm -rf %{buildroot}%{_datadir}/cargo/registry/%{name}-%{version}
# Desktop launcher (takes one image as its argument) + PNG/JPEG associations.
mkdir -p %{buildroot}%{_datadir}/applications
install -Dm644 com.rudd-o.TrimPhoto.desktop \
    %{buildroot}%{_datadir}/applications/com.rudd-o.TrimPhoto.desktop
# Nautilus context-menu extension (shipped by the trimphoto-nautilus subpackage).
mkdir -p %{buildroot}%{_datadir}/nautilus-python/extensions
install -Dm644 nautilus/trimphoto.py \
    %{buildroot}%{_datadir}/nautilus-python/extensions/trimphoto.py

%check
%cargo_test

%files
%attr(0755, root, root) %{_bindir}/trimphoto
%{_datadir}/applications/com.rudd-o.TrimPhoto.desktop
%license LICENSE
%doc AGENTS.md CHANGES.md README.md SPEC.md TODO.md

%package nautilus
Summary:        Nautilus context-menu entry to edit images with TrimPhoto
Requires:       %{name}%{?_isa} = %{version}-%{release}
Requires:       nautilus-python

%description nautilus
Adds an "Edit with TrimPhoto" entry to the Nautilus context menu for PNG and
JPEG files, opening the selection in TrimPhoto for editing.

%files nautilus
%{_datadir}/nautilus-python/extensions/trimphoto.py

%changelog
* Wed Dec 30 2026 Manuel Amador (Rudd-O) <rudd-o@rudd-o.com> - 0.2.1-%{mybuildnumber}
- Nautilus: a single "Edit with TrimPhoto" entry for the whole selection;
  the extension installs under the data directory.

* Thu Dec 24 2026 Manuel Amador (Rudd-O) <rudd-o@rudd-o.com> - 0.2.0-%{mybuildnumber}
- More fit-in-box resize presets (640×480, 1280×720, 1920×1080) behind a
  menu-style More button, labelled to the image's orientation.

* Wed Dec 23 2026 Manuel Amador (Rudd-O) <rudd-o@rudd-o.com> - 0.1.0-%{mybuildnumber}
- Initial packaging of trimphoto (renamed from quickpicedit).
- Install a desktop launcher (one image argument) and register image/png and
  image/jpeg associations.
