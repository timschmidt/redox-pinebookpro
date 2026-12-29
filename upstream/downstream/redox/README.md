# redox downstream review

[Downstream only](../README.md). Original changes by Timothy Schmidt with Claude Opus 5.5.
Base `f71658dfca2b978bee55a4c19d95ab926a948c21`. [Replay manifest](series.json).

| Diff | Scope | Source commits |
| --- | --- | --- |
| [1](001-src-cook-script-rs.patch) | src/cook/script.rs | 6cbd7d826, a7d27f3fa, f3c55d50e, 2edda4710 |
| [2](002-config-base-toml.patch) | config/base.toml | 8a73ccfd8, 2c33ec539, 6b4bc19cd, ac7699d03, 80d9d3fd5, ddfad340f, c30f5aa74 |
| [3](003-recipes-archives-xz-xz-command-tree-and-bc-in-the-image.patch) | recipes/archives/xz — xz command, tree and bc in the image | a169b872f |
| [4](004-recipes-core-coreutils.patch) | recipes/core/coreutils | 57f98f342, f4ee751f5, 37e84721b |
| [5](005-recipes-core-extrautils.patch) | recipes/core/extrautils | 585f4d1aa, ea0615c01, 1f80fad6d |
| [6](006-recipes-core-netutils-netutils-from-the-local-branch-host-nslookup.patch) | recipes/core/netutils — netutils from the local branch (host, nslookup) | cc4ecbf3e |
| [7](007-recipes-core-redoxfs.patch) | recipes/core/redoxfs | d662918ba, 3c3d0971a, 64f43f095, efe8ede52, f4ee751f5, e7a3a6cf3, 4ebc1982b, 2f51be774, a33e1c285, 9a6cccb21, 4443f3b2f, 4ad8dc7b5, 892d3ef63, babec088a, cc0e4669f, d4b37ec1e, 5e9ad275c, 5f635d5a3, 63efaddb5, 88ae0a696, 50672115f, d6c0bb877 |
| [8](008-recipes-core-userutils.patch) | recipes/core/userutils | 7fb58b6d9, 430cef274 |
| [9](009-recipes-core-uutils.patch) | recipes/core/uutils | 73cb9015b, c981a2b1e, 1b92313e3, f4ee751f5, 83e132cb6, a7010aeca, 15ceead2d, 76b57d0f0, 430cef274 |
| [10](010-recipes-cosmic-cosmic-edit-cosmic-edit-cosmic-term-build-from-sour.patch) | recipes/cosmic/cosmic-edit — cosmic-edit, cosmic-term: build from source with the cached icon lookup | 89cb58128 |
| [11](011-recipes-cosmic-cosmic-files.patch) | recipes/cosmic/cosmic-files | a42dd50a2, 8a73ccfd8, ed03677f4 |
| [12](012-recipes-cosmic-cosmic-monitor-cosmic-monitor-cosmic-reader-use-the.patch) | recipes/cosmic/cosmic-monitor — cosmic-monitor, cosmic-reader: use the cached icon lookup | b71adc6d5 |
| [13](013-recipes-cosmic-cosmic-reader.patch) | recipes/cosmic/cosmic-reader | a64d42d71, b71adc6d5 |
| [14](014-recipes-cosmic-cosmic-term.patch) | recipes/cosmic/cosmic-term | 89cb58128, a77547fca |
| [15](015-recipes-demos-cmatrix-pinebookpro-helix-fish-onefetch-and-cmatrix.patch) | recipes/demos/cmatrix — pinebookpro: helix, fish, onefetch and cmatrix build for aarch64 | e7ede1e63 |
| [16](016-recipes-demos-glutin-glutin-rust64-rustual-boy-build-for-aarch64.patch) | recipes/demos/glutin — glutin, rust64, rustual-boy: build for aarch64 | b2c208d76 |
| [17](017-recipes-dev-autoconf-m4-tested-on-aarch64-autoconf-depends-on-it-a.patch) | recipes/dev/autoconf — m4: tested on aarch64; autoconf depends on it; add to pinebookpro | 31ad25f56 |
| [18](018-recipes-dev-gcc13.patch) | recipes/dev/gcc13 | f78a13f98, 2257bae5c |
| [19](019-recipes-dev-libtool-libtool-use-the-target-s-paths-and-tool-names.patch) | recipes/dev/libtool — libtool: use the target's paths and tool names | 1ba52cb86 |
| [20](020-recipes-dev-llvm21-native-c-c-compiler-on-the-pinebook-pro-clang21.patch) | recipes/dev/llvm21 — Native C/C++ compiler on the Pinebook Pro: clang21 | 97548ad51 |
| [21](021-recipes-dev-luarocks-cookbook-luarocks-installed-scripts-run-the-t.patch) | recipes/dev/luarocks — cookbook, luarocks: installed scripts run the target's interpreter | a7d27f3fa |
| [22](022-recipes-dev-php84-php84-builds-for-aarch64-libyuv-without-neon-asm.patch) | recipes/dev/php84 — php84 builds for aarch64: libyuv without NEON asm, libstdc++ rpath-link; add to the Pinebook Pro image | 396ddea31 |
| [23](023-recipes-dev-python312.patch) | recipes/dev/python312 | 17ee27e05, a8e2d0041, 33bd93161 |
| [24](024-recipes-emulators-flycast-flycast-build-for-aarch64-redox.patch) | recipes/emulators/flycast — flycast: build for aarch64 Redox | 960814b81 |
| [25](025-recipes-emulators-rust64-glutin-rust64-rustual-boy-build-for-aarch.patch) | recipes/emulators/rust64 — glutin, rust64, rustual-boy: build for aarch64 | b2c208d76 |
| [26](026-recipes-emulators-rustual-boy-glutin-rust64-rustual-boy-build-for.patch) | recipes/emulators/rustual-boy — glutin, rust64, rustual-boy: build for aarch64 | b2c208d76 |
| [27](027-recipes-firmware-brcmfmac43456-firmware.patch) | recipes/firmware/brcmfmac43456-firmware | 57fac8bb7, 488ba1584 |
| [28](028-recipes-games-classicube-classicube-fonts-libcurl-and-https-resour.patch) | recipes/games/classicube — classicube: fonts, libcurl and HTTPS resources; start in ~/.classicube | f5ced7d01 |
| [29](029-recipes-games-gigalomania-gigalomania-look-for-the-data-in-usr-gam.patch) | recipes/games/gigalomania — gigalomania: look for the data in /usr/games/gigalomania | b9ffa6b83 |
| [30](030-recipes-games-neverball-sols-build-neverball-syobonaction-and-cosm.patch) | recipes/games/neverball-sols — Build neverball, syobonaction and cosmic-reader for the full image | a64d42d71 |
| [31](031-recipes-games-openjazz-openjazz-pass-the-sdl-include-directory-to.patch) | recipes/games/openjazz — openjazz: pass the SDL include directory to cmake | fa9b4ad56 |
| [32](032-recipes-games-openjk-openjk-install-the-single-player-binary-of-th.patch) | recipes/games/openjk — openjk: install the single-player binary of the target's architecture | 8a9b5b0be |
| [33](033-recipes-games-sopwith-sopwith-let-users-record-high-scores.patch) | recipes/games/sopwith — sopwith: let users record high scores | 3abf6221f |
| [34](034-recipes-gui-orbutils-camera-patch.patch) | recipes/gui/orbutils/camera.patch | 6743dde15, 76a078786 |
| [35](035-recipes-gui-orbutils-utmp-patch-orbutils-orblogin-writes-login-rec.patch) | recipes/gui/orbutils/utmp.patch — orbutils: orblogin writes login records | 9f5ce599b |
| [36](036-recipes-gui-orbutils-wifi-patch.patch) | recipes/gui/orbutils/wifi.patch | bcc1646e9, ee9c82909, 8166f5268 |
| [37](037-recipes-libs-libffi-libffi-closures-in-executable-mappings-build-i.patch) | recipes/libs/libffi — libffi: closures in executable mappings; build it from source | 74611eb67 |
| [38](038-recipes-libs-libgcc-native-c-c-compiler-on-the-pinebook-pro-clang2.patch) | recipes/libs/libgcc — Native C/C++ compiler on the Pinebook Pro: clang21 | 97548ad51 |
| [39](039-recipes-libs-libmpfr-libmpfr-gcc13-fixes-for-native-aarch64-builds.patch) | recipes/libs/libmpfr — libmpfr, gcc13: fixes for native aarch64 builds | f78a13f98 |
| [40](040-recipes-libs-libpsl-gnutls3-libpsl-libtasn1-libsoup-unifdef-build.patch) | recipes/libs/libpsl — gnutls3, libpsl, libtasn1, libsoup, unifdef: build on hosts without gtk-doc, patchelf or unifdef | fcbdbdb02 |
| [41](041-recipes-libs-libstdcxx-native-c-c-compiler-on-the-pinebook-pro-cla.patch) | recipes/libs/libstdcxx — Native C/C++ compiler on the Pinebook Pro: clang21 | 97548ad51 |
| [42](042-recipes-libs-libuv-libuv-report-cpus-memory-and-uptime-on-redox.patch) | recipes/libs/libuv — libuv: report CPUs, memory and uptime on Redox | 4b7bf9cca |
| [43](043-recipes-libs-mesa.patch) | recipes/libs/mesa | 0a4150beb, 5070e9d5e, bd20a7855, 0ddbe2576, a95e17329, e387127a3 |
| [44](044-recipes-libs-openssl3.patch) | recipes/libs/openssl3 | ef1a7a7c1, 99d430a87 |
| [45](045-recipes-libs-sdl-gfx-build-neverball-syobonaction-and-cosmic-reade.patch) | recipes/libs/sdl-gfx — Build neverball, syobonaction and cosmic-reader for the full image | a64d42d71 |
| [46](046-recipes-libs-sdl2.patch) | recipes/libs/sdl2 | 9509d2c92, d779e3e6f |
| [47](047-recipes-libs-sdl2-gfx-pinebookpro-24-more-cross-compiled-packages.patch) | recipes/libs/sdl2-gfx — pinebookpro: 24 more cross-compiled packages | 26050943e |
| [48](048-recipes-net-http-simple-http-server-pinebookpro-24-more-cross-comp.patch) | recipes/net/http/simple-http-server — pinebookpro: 24 more cross-compiled packages | 26050943e |
| [49](049-recipes-net-nginx-nginx-drop-mno-outline-atomics-from-the-host-typ.patch) | recipes/net/nginx — nginx: drop -mno-outline-atomics from the host type probes; add to the Pinebook Pro image | 7ca8e1b3c |
| [50](050-recipes-net-openssh-openssh-sshd-works-on-redox.patch) | recipes/net/openssh — openssh: sshd works on Redox | 1870b20b9 |
| [51](051-recipes-terminal-fish-shell.patch) | recipes/terminal/fish-shell | e7ede1e63, 23630c013 |
| [52](052-recipes-text-diffutils-diffutils-build-from-source-diff-u-and-c-pr.patch) | recipes/text/diffutils — diffutils: build from source; diff -u and -c printed nothing | 27e7e1e36 |
| [53](053-recipes-text-helix-pinebookpro-helix-fish-onefetch-and-cmatrix-bui.patch) | recipes/text/helix — pinebookpro: helix, fish, onefetch and cmatrix build for aarch64 | e7ede1e63 |
| [54](054-recipes-text-vim-vim-build-from-source-without-the-gvim-launcher-e.patch) | recipes/text/vim — vim: build from source without the gvim launcher entry | 7b54a91ed |
| [55](055-recipes-tools-fd-fd-v10-5-2-for-redox-in-the-image.patch) | recipes/tools/fd — fd: v10.5.2 for Redox, in the image | 6046cc30f |
| [56](056-recipes-tools-gnu-binutils-gcc13-gnu-binutils-native-toolchain-for.patch) | recipes/tools/gnu-binutils — gcc13, gnu-binutils: native toolchain for aarch64 Redox | 2257bae5c |
| [57](057-recipes-tools-gnu-grep-gnu-grep-stop-aborting-on-i-with-several-pa.patch) | recipes/tools/gnu-grep — gnu-grep: stop aborting on -i with several patterns | 8133bd54b |
| [58](058-recipes-tools-onefetch-pinebookpro-helix-fish-onefetch-and-cmatrix.patch) | recipes/tools/onefetch — pinebookpro: helix, fish, onefetch and cmatrix build for aarch64 | e7ede1e63 |
| [59](059-recipes-tools-sed-sed-build-from-source-with-relibc-s-real-locale.patch) | recipes/tools/sed — sed: build from source with relibc's real locale and time behaviour | 0d50b31fc |
| [60](060-recipes-tools-tokei-pinebookpro-12-more-cross-compiled-programs.patch) | recipes/tools/tokei — pinebookpro: 12 more cross-compiled programs | 7b6213d6d |
| [61](061-recipes-tools-uutils-grep-pinebookpro-uutils-sed-grep-diff-and-cmp.patch) | recipes/tools/uutils-grep — pinebookpro: uutils sed, grep, diff and cmp instead of GNU | 78178108e |
| [62](062-recipes-wip-archives-ouch-ouch-build-for-redox-and-ship-it.patch) | recipes/wip/archives/ouch — ouch: build for Redox and ship it | a443b3598 |
| [63](063-recipes-wip-db-sqlite3-sqlite3-build-with-fts3-4-5-and-r-tree.patch) | recipes/wip/db/sqlite3 — sqlite3: build with FTS3/4/5 and R*Tree | fbb9392a6 |
| [64](064-recipes-wip-demos-mesa-demos-mesa-demos-egl-demos-for-orbital-no-g.patch) | recipes/wip/demos/mesa-demos — mesa-demos: EGL demos for Orbital, no GLUT | 5acd69beb |
| [65](065-recipes-wip-demos-stars-sdl-stars-sdl-let-gnu-ld-find-libsdl2-s-de.patch) | recipes/wip/demos/stars-sdl — stars-sdl: let GNU ld find libSDL2's dependencies; add to pinebookpro | 48e3913b8 |
| [66](066-recipes-wip-dev-git-tools-lazygit-go-lazygit-redox-arm64.patch) | recipes/wip/dev/git-tools/lazygit — go, lazygit: redox/arm64 | d52f94b16 |
| [67](067-recipes-wip-dev-ide-geany-geany-link-with-libiconv-libintl-needs-i.patch) | recipes/wip/dev/ide/geany — geany: link with libiconv (libintl needs it); builds for aarch64 | 62298d214 |
| [68](068-recipes-wip-dev-lang-go.patch) | recipes/wip/dev/lang/go | d52f94b16, a7c00490d |
| [69](069-recipes-wip-dev-lang-nodejs-21-nodejs-21-drop-mbranch-protection-f.patch) | recipes/wip/dev/lang/nodejs-21 — nodejs-21: drop -mbranch-protection for the host tools | 84b861a04 |
| [70](070-recipes-wip-dev-lang-perl5.patch) | recipes/wip/dev/lang/perl5 | 57e378f87, cca620547 |
| [71](071-recipes-wip-dev-other-claude-code-claude-code-package-claude-code.patch) | recipes/wip/dev/other/claude-code — claude-code: package Claude Code and add it to the Pinebook Pro image | 355f1dde3 |
| [72](072-recipes-wip-dev-other-tcl.patch) | recipes/wip/dev/other/tcl | 26050943e, 2edda4710, f24c19dff |
| [73](073-recipes-wip-dev-other-unifdef-gnutls3-libpsl-libtasn1-libsoup-unif.patch) | recipes/wip/dev/other/unifdef — gnutls3, libpsl, libtasn1, libsoup, unifdef: build on hosts without gtk-doc, patchelf or unifdef | fcbdbdb02 |
| [74](074-recipes-wip-dev-python-python3-setuptools-cookbook-no-user-site-in.patch) | recipes/wip/dev/python/python3-setuptools — cookbook: no user site in python builds; python3-setuptools from the sdist | 6cbd7d826 |
| [75](075-recipes-wip-dev-rust-tools-scriptisto-scriptisto-update-libc-so-it.patch) | recipes/wip/dev/rust-tools/scriptisto — scriptisto: update libc so it builds for aarch64 (c_char is u8 there) | ae211d510 |
| [76](076-recipes-wip-files-tree-xz-command-tree-and-bc-in-the-image.patch) | recipes/wip/files/tree — xz command, tree and bc in the image | a169b872f |
| [77](077-recipes-wip-gnome-gimp-gimp-build-on-aarch64-optional-g-ir-compile.patch) | recipes/wip/gnome/gimp — gimp: build on aarch64 (optional g-ir-compiler, rpath-link, libstdcxx) | 621d58c97 |
| [78](078-recipes-wip-gnome-hitori-hitori-build-without-the-help-pages-they.patch) | recipes/wip/gnome/hitori — hitori: build without the help pages (they need itstool on the build machine) | f1840d257 |
| [79](079-recipes-wip-libs-gnome-gexiv2-gimp-build-on-aarch64-optional-g-ir.patch) | recipes/wip/libs/gnome/gexiv2 — gimp: build on aarch64 (optional g-ir-compiler, rpath-link, libstdcxx) | 621d58c97 |
| [80](080-recipes-wip-libs-gnome-librsvg-librsvg-build-on-aarch64-libc-c-cha.patch) | recipes/wip/libs/gnome/librsvg — librsvg: build on aarch64 (libc c_char, loader cache at boot) | 753c80af1 |
| [81](081-recipes-wip-libs-gnome-libsoup-gnutls3-libpsl-libtasn1-libsoup-uni.patch) | recipes/wip/libs/gnome/libsoup — gnutls3, libpsl, libtasn1, libsoup, unifdef: build on hosts without gtk-doc, patchelf or unifdef | fcbdbdb02 |
| [82](082-recipes-wip-libs-media-exiv2.patch) | recipes/wip/libs/media/exiv2 | 7f1ed4b4c, 621d58c97 |
| [83](083-recipes-wip-libs-media-libnsgif-libnsgif-install-in-the-same-make.patch) | recipes/wip/libs/media/libnsgif — libnsgif: install in the same make run as the build | 8a222e76d |
| [84](084-recipes-wip-libs-media-libyuf-php84-builds-for-aarch64-libyuv-with.patch) | recipes/wip/libs/media/libyuf — php84 builds for aarch64: libyuv without NEON asm, libstdc++ rpath-link; add to the Pinebook Pro image | 396ddea31 |
| [85](085-recipes-wip-libs-other-libpoppler-libpoppler-don-t-let-cmake-find.patch) | recipes/wip/libs/other/libpoppler — libpoppler: don't let CMake find the build machine's Boost | a75e679b0 |
| [86](086-recipes-wip-libs-other-libtasn1-gnutls3-libpsl-libtasn1-libsoup-un.patch) | recipes/wip/libs/other/libtasn1 — gnutls3, libpsl, libtasn1, libsoup, unifdef: build on hosts without gtk-doc, patchelf or unifdef | fcbdbdb02 |
| [87](087-recipes-wip-libs-other-libxmlb-libxmlb-build-without-gtk-doc-and-t.patch) | recipes/wip/libs/other/libxmlb — libxmlb: build without gtk-doc and tests (no gtkdoc-scan on the build machine) | b90a26758 |
| [88](088-recipes-wip-libs-other-m4-m4-tested-on-aarch64-autoconf-depends-on.patch) | recipes/wip/libs/other/m4 — m4: tested on aarch64; autoconf depends on it; add to pinebookpro | 31ad25f56 |
| [89](089-recipes-wip-libs-security-gnutls3-gnutls3-libpsl-libtasn1-libsoup.patch) | recipes/wip/libs/security/gnutls3 — gnutls3, libpsl, libtasn1, libsoup, unifdef: build on hosts without gtk-doc, patchelf or unifdef | fcbdbdb02 |
| [90](090-recipes-wip-libs-suite-raylib-raylib-build-for-redox-with-gl-2-1-a.patch) | recipes/wip/libs/suite/raylib — raylib: build for Redox with GL 2.1 and add it to the image | b26ba4174 |
| [91](091-recipes-wip-math-bc-xz-command-tree-and-bc-in-the-image.patch) | recipes/wip/math/bc — xz command, tree and bc in the image | a169b872f |
| [92](092-recipes-wip-net-other-nspr-nspr-build-for-aarch64.patch) | recipes/wip/net/other/nspr — nspr: build for aarch64 | f14156119 |
| [93](093-recipes-wip-rs-uutils-diffutils.patch) | recipes/wip/rs/uutils-diffutils | 78178108e, abef46b43, 67e33c1e6 |
| [94](094-recipes-wip-rs-uutils-findutils-pinebookpro-uutils-findutils-find.patch) | recipes/wip/rs/uutils-findutils — pinebookpro: uutils findutils (find and xargs) | efa260cf9 |
| [95](095-recipes-wip-rs-uutils-hostname-uutils-hostname-local-pinebookpro-b.patch) | recipes/wip/rs/uutils-hostname — uutils-hostname: local pinebookpro branch (builds for Redox) | 105f59312 |
| [96](096-recipes-wip-rs-uutils-procps.patch) | recipes/wip/rs/uutils-procps | 57f98f342, 9f8011913, 49cd9222e |
| [97](097-recipes-wip-rs-uutils-util-linux.patch) | recipes/wip/rs/uutils-util-linux | 768da1ef1, 1f80fad6d, b93eac8ca, 2efba3a2d, 0ba59aa09, eb62256f9, 1bba969a8, 5094b290b |
| [98](098-recipes-wip-shells-zsh-pinebookpro-24-more-cross-compiled-packages.patch) | recipes/wip/shells/zsh — pinebookpro: 24 more cross-compiled packages | 26050943e |
| [99](099-recipes-wip-term-tmux-tmux-use-poll-on-redox-as-on-linux.patch) | recipes/wip/term/tmux — tmux: use poll on Redox, as on Linux | fac10820f |
| [100](100-recipes-wip-text-neovim.patch) | recipes/wip/text/neovim | 382e69332, e55c81537, f5afa39b4, 949e54a10 |
| [101](101-recipes-wip-tools-less-less-gnu-less-633-replaces-the-extrautils-p.patch) | recipes/wip/tools/less — less: GNU less 633 replaces the extrautils pager | 585f4d1aa |
| [102](102-recipes-wip-tools-orbital-xdg-open-orbital-xdg-open-add-an-xdg-ope.patch) | recipes/wip/tools/orbital-xdg-open — orbital-xdg-open: add an xdg-open for Redox and install it | f915962d6 |
| [103](103-recipes-wip-wasm-wasmtime-wasmtime-trap-handling-on-aarch64-redox.patch) | recipes/wip/wasm/wasmtime — wasmtime: trap handling on aarch64 Redox | 96894f876 |
| [104](104-recipes-wip-wayland-smallvil.patch) | recipes/wip/wayland/smallvil | a2da38b3c, 9a2b64d02 |
| [105](105-recipes-wip-wayland-softbuffer-wayland-softbuffer-wayland-link-dyn.patch) | recipes/wip/wayland/softbuffer-wayland — softbuffer-wayland: link dynamically; depends on libxkbcommon | 0ee5652e8 |
| [106](106-recipes-wip-wayland-wayland-rs-wayland-rs-link-dynamically-flags-i.patch) | recipes/wip/wayland/wayland-rs — wayland-rs: link dynamically (flags in the target-specific RUSTFLAGS) | 0c8107c0e |
| [107](107-recipes-wip-wayland-winit-wayland-winit-wayland-link-dynamically-d.patch) | recipes/wip/wayland/winit-wayland — winit-wayland: link dynamically; depends on libxkbcommon | eb3b6e555 |
| [108](108-recipes-wip-web-firefox.patch) | recipes/wip/web/firefox | d304a8776, 07d87c816 |
| [109](109-recipes-wip-web-servo.patch) | recipes/wip/web/servo | 1b2ade127, d41ab9d9d, c32e58625 |
| [110](110-recipes-wip-web-webkitgtk3-webkitgtk3-build-for-aarch64-pinebookpr.patch) | recipes/wip/web/webkitgtk3 — webkitgtk3: build for aarch64; pinebookpro: add webkitgtk3 | e1ccc7b8c |
| [111](111-recipes-wip-x11-libxt-libxt-build-makestrs-without-the-target-s-cp.patch) | recipes/wip/x11/libxt — libxt: build makestrs without the target's CPPFLAGS | d6354a5f2 |
| [112](112-recipes-wip-x11-mesa-demos-x11-mesa-demos-x11-build-against-mesa-s.patch) | recipes/wip/x11/mesa-demos-x11 — mesa-demos-x11: build against Mesa's gl.pc (no libglvnd "opengl") | 301e06626 |
| [113](113-recipes-wip-x11-mesa-x11-mesa-x11-xlib-glx-so-glx-programs-no-long.patch) | recipes/wip/x11/mesa-x11 — mesa-x11: xlib GLX, so GLX programs no longer crash | 251d67c05 |
| [114](114-recipes-wip-x11-xserver-xorg-xserver-xorg-build-without-the-glx-ex.patch) | recipes/wip/x11/xserver-xorg — xserver-xorg: build without the GLX extension | 621a8a74d |
| [115](115-recipes-gui-orbutils.patch) | recipes/gui/orbutils | bcc1646e9, 6743dde15, 9f5ce599b |
| [116](116-config-aarch64-pinebookpro-minimal-toml.patch) | config/aarch64/pinebookpro/minimal.toml | 74474eed3, c54b986d6, 57fac8bb7 |
| [117](117-config-aarch64-pinebookpro-desktop-toml.patch) | config/aarch64/pinebookpro/desktop.toml | c54b986d6, 57fac8bb7 |
| [118](118-config-aarch64-pinebookpro-full-toml.patch) | config/aarch64/pinebookpro/full.toml | 488ba1584, a64d42d71, a42dd50a2, 89cb58128, 355f1dde3, f915962d6, bcc1646e9, 0a4150beb, 9509d2c92, 27e7e1e36, 0d50b31fc, 7b54a91ed, b27432d11, 50de8bee5, 7b6213d6d, 6fea66e32, e7ede1e63, 26050943e, 6b5dc6bc4, 57e378f87, 7ca8e1b3c, 396ddea31, 382e69332, a8ac7f858, b26ba4174, 73cb9015b, 97548ad51, afd9fb107, 1fec291f9, 31ad25f56, a56b49e2d, 48e3913b8, 585f4d1aa, ea0615c01, 78178108e, efa260cf9, 768da1ef1, adca394d3, 57f98f342, 17ee27e05, 6046cc30f, f0d9b1a7f, a169b872f, cc4ecbf3e, 7fb58b6d9, a443b3598, 2acb75172, c53fa4c42, bee91bc35, 1f65d2d16, 0659df66d, ef1a7a7c1, 790d028dd, 74611eb67, 059fd152b, 1ae4f4005, 2bb0a7d06, 00a8f26c9, 643ce7fac, 0bbf61df3, 05c38e117, 06bd72dc2, 8c7d70214, 6acf272be, 249e176b0, 1b2ade127, e1ccc7b8c, 06cdf27a5, 4e0a13d22, 380bf0f82 |
| [119](119-archive-checksums.patch) | Pin full-profile archive inputs (Codex) | f07cbfe9c |
| [120](120-profiled-readiness.patch) | profiled startup without profiling (Codex) | fa180f233 |
| [121](121-aarch64-libgcc.patch) | Link the AArch64 unwind helpers (Codex) | 65597dd22 |
| [122](122-published-repository.patch) | Refresh images after package publication (Codex) | dc80507a9 |
| [123](123-libgmp-shared.patch) | Use the target linker flags when configuring GMP (Codex) | 8a09adff9 |
| [124](124-binary-index-cache.patch) | Reuse the package index between online and offline builds (Codex) | dd2533124 |
| [125](125-stable-cook-lists.patch) | Keep dependency reports ordered and separate from diagnostics (Codex) | 1f179a59e |
| [126](126-local-binary-repository.patch) | Build from a saved repository of signed binary packages (Codex) | a655f04d2 |
| [127](127-plan-binary-inputs.patch) | List and prefetch the binary inputs of a filesystem build (Codex) | e579be357 |
| [128](128-pkgutils-source.patch) | Use the source-built package manager in each Pinebook profile (Codex) | 31289b2ba |
| [129](129-use-board-pkgar.patch) | Use the board package reader in the host build (Codex) | 9c26debd1 |
| [130](130-gitoxide-target-zlib.patch) | Find the target zlib in the Gitoxide link probe (Codex) | 5b9536fe8 |
| [131](131-shared-prepared-git.patch) | Remember patch state on the shared Git checkout (Codex) | 0982fc23e |
| [132](132-prboom-sdl.patch) | Use the target SDL paths when configuring PrBoom (Codex) | b1f241db7 |
| [133](133-config-sub.patch) | Pin config.sub and accept a verified local copy (Codex) | cb1b081a2 |
| [134](134-additional-checksums.patch) | Check Composer and perl-cross downloads (Codex) | d18997d07 |
| [135](135-go-bootstrap.patch) | Isolate and check the Go bootstrap compiler (Codex) | 4447989de |
| [136](136-rsille-lock.patch) | Lock the standalone rsille showcase dependencies (Codex) | abfdd373e |
| [137](137-sdl-gfx-configure.patch) | Build SDL_gfx without host SDL 1.2 macros (Codex) | 3cac68e16 |
| [138](138-smallvil-lock.patch) | Make the Smallvil redraw patch usable from a fresh checkout (Codex) | 03e1d3d7c |
| [139](139-ui-example-locks.patch) | Pin dependency resolution for the UI examples (Codex) | 9a72f3ce1 |
| [140](140-application-locks.patch) | Retain the tested lci, perg and rusty-checkers dependencies (Codex) | dd39a5125 |
| [141](141-rust-demo-locks.patch) | Lock the remaining Rust examples in the full system (Codex) | f52d1af20 |
| [142](142-shared-cxx-unwind.patch) | Use the cross toolchain unwinder in every Pinebook Pro profile (Codex) | b7bbf3fae |
| [143](143-launcher-battery.patch) | Display power scheme measurements without blocking Orbital (Codex) | b6527f54c |
| [144](144-openssl-auxv.patch) | Use the AArch64 CPU features already exported by relibc (Codex) | 88a1ec61c |
| [145](145-git-patch-additions.patch) | Reset Git recipe patch additions on reprepare (Codex) | de64ab960 |
| [146](146-llvm-once.patch) | Avoid nested pass registration deadlocks on no-TLS libstdc++ (Codex) | 0eb522e2b |
| [147](147-full-llvm-source.patch) | Select the patched LLVM stack for native builds on Pinebook Pro (Codex) | 139c72429 |
| [148](148-winit-examples-lock.patch) | Lock the Winit examples before fetching dependencies (Codex) | dcea750ca |
| [149](149-rk3399-dptx-firmware.patch) | Package the RK3399 DisplayPort transmitter firmware (Codex) | c4fcd3122 |
| [150](150-pinebook-display-firmware.patch) | Install the display firmware on the three Pinebook Pro images (Codex) | 7796ab3e1 |
| [151](151-servo-fetch-locked.patch) | Fetch locked Servo sources before offline metadata (Codex) | c2671a7bb |

### Review note for 119

Cookbook reads `source.blake3`. The bash-completion 2.17.0 release archive
matches the existing value under the ignored `b3sum` key. The other 33
values fingerprint the cached tarballs used by the development build,
including build dependencies. They detect changed downloads. They do
not establish independent upstream authenticity. Review any mismatch
against the versioned URL and project release before changing a digest.

### Review note for 120

On a kernel with no profiling endpoints, profiled's child exited with
status zero before notifying the parent. The parent saw EOF, reported
EIO and panicked. The [standalone daemon patch](../../../sources/redox/recipes/core/profiled/no-profiling.patch)
applies at `1c3a42e197fe504d761b427c120c103e102c7eac`. It sends
readiness on this successful no-op path and defers allocating 64 MiB.
Test a normal kernel for clean exit and a profiling kernel for output
records. The latter still needs validation.

### Review note for 121

The GCC 13.2 prefix downloaded on December 29 has references from
`libgcc_eh.a` to `__aarch64_cas8_acq_rel` and `__aarch64_swp8_acq_rel`.
A static Rust hello-world and RedoxFS both failed to link. With
`-Clink-arg=-lgcc` they linked, as did the base workspace and redox-slot
(with [base 299](../base/299-standalone-target-flags.patch)).
Please check this ordering for GCC and Clang as well as dynamic
recipes. The Rust target specification or compiler distribution could
supply this dependency directly in a future prefix. This workaround
targets Cargo builds for aarch64-unknown-redox only.

### Review note for 122

The image stayed unchanged after a successful standalone kernel build.
Have the profile tag depend on the shared target repository index if
present. The Make test covers a new checkout, a no-op rebuild and
publication after a build. Please check profile switching, where a
source-built package and a downloaded binary may have the same name.
The change intentionally re-evaluates selection after other profiles
publish packages. It does not watch uncommitted source edits.

### Review note for 123

A clean AArch64 build of MPFR failed with R_AARCH64_ADR_PREL_PG_HI21
relocations from non-PIC libgmp.a members. GMP's generated Makefile
still contained --static. Preserve the host-toolchain setup and point
the target configure helper at the regenerated script. The fresh build
now installs both libgmp.a and libgmp.so.10.5.0, and readelf reports
libgmp.so.10 in libmpfr.so's NEEDED entries. Please check a native
toolchain build and other architectures before generalizing the result.

### Review note for 124

The index reader used repo_<host>_<target>.toml and the writer used
<target>_repo.toml. Repeated invocations kept downloading the index.
Pass one path to both operations, publish via rename, and keep stale
data available for offline access. Avoid initiating a network request
for a missing public key or missing index in offline mode.

Ran the 15 Cookbook tests, including cache population, expiry and
malformed TOML. Online and offline AArch64 minimal cook-list runs
selected the same packages and dependency sets. An independent
ordering issue in the CSV display changed two dependency names'
positions. This change does not affect locally built repo.toml.

### Review note for 125

An online/offline comparison of the same plan in two invocations
emitted xz;bzip2 and bzip2;xz. The CSV also included messages for
Git revisions on recipes using binary packages. Sort traversal and
both list fields and send diagnostics to stderr.

Ran the 16 library tests, then five fresh cook-list processes for
each AArch64 profile using an initial online plan and four offline
plans. All five reports matched in each profile. Each of the 2,400
rows contained exactly five fields.

### Review note for 126

Pinned source recipes can still depend on binary packages whose
server index changes between builds. An explicit local directory
now supplies the public key, target index, package metadata and
archives. Missing inputs fail without network fallback. Validate
the selected metadata and signed header before populating the
cache in either mode. The ordinary archive extractor remains in use.

Cookbook tests passed. In an empty temporary tree, netdb staged
offline. Missing index, missing archive, different metadata and
another valid package in place of netdb all failed before staging.
A separate online build fetched the original archive byte for byte.
Use a fresh target directory when switching repositories. This covers
the package source and does not vendor Git, Cargo or tar sources.

### Review note for 127

With a mixed source and binary filesystem, deciding which files to
save for an offline build requires the resolved rules, including
packages missing from the binary repository. The new cook-list
display lists the archives fetched by each binary recipe. The fetch
filter uses the same resolution, including binary dependencies of
source recipes. Existing flags and CSV columns keep their meanings.

The 17 Cookbook library tests passed. A three-profile AArch64 run
listed 16, 29 and 74 packages and fetched exactly their combined
85 files plus metadata. The local repository test also exercises
a missing binary that would otherwise fall back to a source fetch.
No patch or message has been submitted.

### Review note for 128

Build the AArch64 package manager from the companion pkgutils
snapshot, which starts at the source identifier of the prebuilt
0.3.3 package. Local recipe URLs are omitted here as in the earlier
component integrations. Use setup-pinebookpro.py to substitute the
pkgutils origin in the tracked recipe. Retain the existing source
snapshot selections of RedoxFS and desktop libxkbcommon.

A persistent minimal image booted with six CPUs in QEMU. The pkg
executable matched its recipe stage and listed every installer
selection, including itself, with networking disabled.

### Review note for 129

Use the sibling pkgutils checkout from setup-pinebookpro.py
when testing this port. All three pkgar crates need the same source.
A single archive writer preserves the previous creation behavior.

Cookbook built with --locked and all 17 library tests passed.
A local mirror served a signed archive and rejected mismatched
metadata, another signed archive, a missing file and a missing
repository index. See the pkgutils series for the memory comparison.
These relative paths are for the port. A future upstream integration
would use a suitable release of the pkgutils libraries.

### Review note for 130

Please review the target-only CFLAGS in the Gitoxide recipe. With
libz-sys 1.1.28, the cc-rs smoke test failed to find -lz and the
linker reported duplicate allocations and panic symbols in gix.
Adding the target -L path made the same C test link. A fresh
aarch64 full build got past Gitoxide 0.54.0 and readelf reports
libz.so.1 on both gix and ein. Static builds were not exercised.

### Review note for 131

Please review the separation of Git checkout identity from package
metadata. A full AArch64 cookbook build prepares the ARM64 Go port
and later needs host:go. A reset leaves new files from the first
patch, which prevented the second target from using the same sources.

The host unit test covers legacy metadata, differing target state,
new commits and patches, and interrupted preparation. A fresh Go
checkout in the full build applied the series once. Both go and
host:go built. This does not clean arbitrary untracked source files.

### Review note for 132

Please try this on a clean host without SDL development packages.
The release ships AM_PATH_SDL in aclocal.m4. Regenerating it failed
before the target sysroot was available. The release configure also
used a different variable for flags than for the SDL version check.

Checked both SDL paths in the generated Makefile. The AArch64 Redox
build produced the client and server. Gameplay was not tested.

### Review note for 133

Please review GNU_CONFIG_GET and the four remaining direct callers.
They previously downloaded master on each preparation. The helper
accepts COOKBOOK_CONFIG_SUB or fetches the pinned revision. Both paths
use the same digest.

Checked the upstream bytes against several staged copies, used the
local file with the compiled Cookbook on PrBoom, and tested replacement
of a link, rejection of corrupt data and AArch64 canonicalization.

### Review note for 134

Please check the SHA-256 values against Composer 2.8.12 and the upstream
perl-cross 1.6 release. Both scripts run outside the regular tar archive
fetch path.

Fresh downloads matched the clean build. Deliberately short downloads
stopped before installation and extraction. Neither change affects the
version or the selected target files.

### Review note for 135

Please try a build on a host without Go and a build with an explicit
GOROOT_BOOTSTRAP. The default now verifies the official Linux archive
and extracts it privately after the source sync. This diff applies
after 68. The [Go target patches](../go/) remain in their own queue.

Built both Linux amd64 and Redox arm64 with the amd64 archive. The
staged host compiler cross-built a Redox program. The corrupt-cache
checks cover both hosts. A native arm64 Linux host was not tested.

### Review note for 136

A clean build of 1fbe811 failed with E0425 in rustix 0.38.44. The
showcase lives outside the workspace. Please check the separate lock
used by cargo install and revisit it when rustix supports the renamed
Redox constant.

The AArch64 package installed successfully after pinning libc 0.2.191
and again after copying this lock. This resolves the build only.
Terminal interactions have not been tested.

### Review note for 137

The source step failed on a clean host with an undefined AM_PATH_SDL.
I kept the release configure, including its own SDL checks, and updated
config.sub as before. The AArch64 full build then packaged SDL_gfx
2.0.27 with the target sdl1 dependency. I did not run an SDL application
on the board for this change.

### Review note for 138

On a clean full build Smallvil could not select a winit revision.
The source fork does not track Cargo.lock. This is the lock from the
previous working checkout of the same Smithay commit 13488e2, including
winit f2cbeed. Source preparation checks its hash and the build restores
it on exit. AArch64 packaging completed in the isolated full build.
I have not retested the compositor's redraw behavior on the laptop.

### Review note for 139

Please review these recipe-local lockfiles for projects that leave
Cargo.lock out of Git. They preserve the AArch64 full build's versions.
The library checkouts keep their original manifests. On fresh archives of
the pinned revisions, the Redox Cargo tool accepted each lockfile with
metadata --locked --offline for aarch64-unknown-redox.

### Review note for 140

These three application recipes otherwise choose dependencies on the
first Cargo fetch. One uses an unpinned Git dependency. Please check
the local lockfile copies in each source preparation step. I restored
each lock from the full build and ran Redox Cargo metadata with
--locked --offline for aarch64-unknown-redox on clean Git archives.

### Review note for 141

The six demo repositories omit Cargo.lock. Please review these
recipe-local inputs and the digest checks. The versions are from a
successful cross-build. Each was accepted by the Redox Cargo tool
with metadata --locked --offline on the pinned source archive.

No upstream checkout or source manifest needs changing. Updating any
of these versions requires updating the recipe digest as well.

### Review note for 142

Please check the AArch64 binary libgcc package's support for shared
object unwinding. Its libgcc_s.so.1 lacks the dl_iterate_phdr import.
Throwing std::runtime_error through shared libstdc++ and catching by
const std::exception & aborted in __cxa_throw on an emulated AArch64
installation. Changing only libgcc_s.so.1 to the copy from the cross
toolchain restored the catch in programs built by Clang++ and G++.

The minimal and desktop Pinebook Pro profiles now select the same
source recipe as full. Both rebuilt disks passed the exception and
destructor test with six CPUs in QEMU. When a refreshed binary passes
this test the profile overrides can be reconsidered. Board testing of
the C++ probe is outstanding.

### Review note for 143

The launcher can consume the read-only status exposed by the board
power daemon without importing hardware-specific code. Please review
the scheme field names, the warning display and the new login scheme
entry. A single worker samples every five seconds and a stalled read
cannot start more workers.

To review the UI in isolation, apply battery.patch to the pinned
Orbutils after the Wi-Fi changes. Its Rust tests cover unprofiled
gauges, high voltage, unavailable measurements and stale data. The
desktop cross-build and a graphical QEMU login passed. QEMU has no
gauge. Visual verification of physical readings is still pending.

### Review note for 144

Please consider using the existing getauxval path in armcap.c on
AArch64 Redox. This recipe change requires sys/auxv.h and falls back
to the existing behavior with older headers. No algorithm is changed.

With the stock recipe I saw 14 handled illegal instructions for two
Cargo starts in a six-CPU QEMU guest. The revised libcrypto imports
getauxval and the exceptions disappeared in three repeat boots.
This depends on the kernel hwcap scheme entry and the corresponding
relibc implementation. The minimal upstream delta is auxv.patch.

### Review note for 145

When a Git recipe adds a file, changing the patch series left that file in the shared checkout and the next prepare failed. I saw this with the Orbutils Wi-Fi chooser. Please review using git apply --intent-to-add after a successful check and resetting when the last patch is dropped. Archive and legacy patch(1) inputs retain their existing path. All 19 library tests passed. In a second fixture I applied and reset all four Orbutils patches twice with an unrelated untracked file present. Existing untracked files from older builds are deliberately left alone.

### Review note for 146

Please consider this narrow LLVM configuration change for Redox builds
with libstdc++ lacking _GLIBCXX_HAVE_TLS. A native cargo run could block
all workers while registering passes. In one trace a worker waited on
the RABasic initializer while holding the global mutex. The initializer
itself needed that mutex to register LiveRegMatrix. See also GCC PR 97949.

The port's tests/guest-toolchain.sh reproduces this with an offline
Cargo project. It also exercises pthreads and C++ exceptions. Four
six-CPU boots stalled before the change and five have passed since.
The check is specific to LLVM. A general fix belongs in libstdc++.

### Review note for 147

Please review the full profile selection alongside the LLVM recipe change.
The prebuilt LLVM predates the once-flag fix. The full profile already
builds Clang from this tree. The linker, runtime and library now follow
the same source policy. I tested native C, C++ and Cargo with a C library
using the AArch64 build in six-CPU QEMU. The physical laptop still needs
a run with the new packages.

### Review note for 148

Please review this lock from the full AArch64 image build. Resolving
from the winit member still uses the workspace root. The cross Cargo
tree command succeeded from that member with --locked --offline, and
the source script rejected a damaged copy before it wrote Cargo.lock.
The lock targets the Redox Winit tree at 7b64401dd16c.

### Review note for 149

Please review the new firmware package for the Cadence transmitter. Both the original firmware and its license are fetched from a pinned linux-firmware release and individually checked. I ran the recipe in a clean staging directory and compared the installed files byte for byte against the release. There is no boot service or automatic firmware loading in this patch.

### Review note for 150

Please review the board-only package selection with rk3399-dptx-firmware. All three profiles contain the same AArch64 driver. The three firmware and notice file checks are also exercised in this port's image tests. No automatic PD negotiation or DP activation is introduced. Hardware verification remains pending.

### Review note for 151

A fresh Cargo home lacked winit when the custom build ran offline metadata. Please check the pinned Redox branch head and the lockfile guard for rebuilds. The original lock fetched successfully and two offline metadata runs produced identical patched locks.
