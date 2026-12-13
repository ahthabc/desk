Name: desk
Version: %{desk_version}
Release: 1
Summary: Desk remote desktop client and agent
License: LicenseRef-Desk
Requires: systemd, libsecret, zenity, font(:lang=zh-cn)
Requires(post): systemd
Requires(preun): systemd
Requires(postun): systemd

# Preserve Flutter AOT, private libraries and binaries byte for byte.
%global __os_install_post %{nil}
%global _build_id_links none

%description
Desk desktop client and its system and graphical session services.

%install
cp -aH "%{_sourcedir}/usr" "%{buildroot}/"

%post
%include %{_sourcedir}/configure

%preun
if [ "$1" = 0 ]; then
%include %{_sourcedir}/remove
fi

%postun
if [ "$1" = 0 ] && [ -d /run/systemd/system ]; then
    systemctl daemon-reload
fi

%files
%defattr(-,root,root,-)
/usr/lib/desk
/usr/bin/desk-agent
/usr/lib/systemd/system/desk-agent.service
/usr/lib/systemd/user/desk-worker.service
/usr/share/applications/desk-app.desktop
/usr/share/icons/hicolor/512x512/apps/desk.png
