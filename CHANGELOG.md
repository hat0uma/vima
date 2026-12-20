# Changelog

## [0.8.0](https://github.com/hat0uma/vima/compare/v0.7.0...v0.8.0) (2026-12-20)


### Features

* add an optional user PATH entry to the Windows installer ([6f54da7](https://github.com/hat0uma/vima/commit/6f54da79fc537cbdce3ef4360e1523be9ab83a7d))
* add browser focus border, blur/scroll/zoom actions, and history state ([2288a42](https://github.com/hat0uma/vima/commit/2288a426338283c9a32a8faf8f13440fc086a460))
* add browser link-hint host commands and overlay badges ([2288a42](https://github.com/hat0uma/vima/commit/2288a426338283c9a32a8faf8f13440fc086a460))
* add browser.hints() Vimium-style link hints Lua API and tests ([2288a42](https://github.com/hat0uma/vima/commit/2288a426338283c9a32a8faf8f13440fc086a460))
* add EmmyLua type annotations to Lua SDK modules ([2288a42](https://github.com/hat0uma/vima/commit/2288a426338283c9a32a8faf8f13440fc086a460))
* add Explorer context menu registration to the Windows package ([91ca50d](https://github.com/hat0uma/vima/commit/91ca50d502f0e032cb6ad332bf7ebf93213c955c))
* add top/bottom jump scrolling to browser scroll API ([2288a42](https://github.com/hat0uma/vima/commit/2288a426338283c9a32a8faf8f13440fc086a460))
* automate Vima Windows releases with Release Please ([585a66d](https://github.com/hat0uma/vima/commit/585a66d2077e0fc9d74da6af594501576bf2507c))
* **browser:** close the focused standalone WebView with Ctrl+W ([277d0f8](https://github.com/hat0uma/vima/commit/277d0f89becd67e3031ef2a773490ece8ef855b8))
* enhance browser UX with link hints, scroll/zoom APIs, and focus indicator ([#5](https://github.com/hat0uma/vima/issues/5)) ([8011f18](https://github.com/hat0uma/vima/commit/8011f18ec1e5e87399bb4a53552bdf47538d2a27))
* expose browser focus/scroll/zoom Lua APIs and proxy-buffer pane defaults ([2288a42](https://github.com/hat0uma/vima/commit/2288a426338283c9a32a8faf8f13440fc086a460))
* register Vima in Windows Open With for text and source files ([c7f36f4](https://github.com/hat0uma/vima/commit/c7f36f42f1a123cda1e59f21b67f0c8400091296))
* **renderer:** synchronize Neovim multicursors and guicursor blinking ([50a8472](https://github.com/hat0uma/vima/commit/50a847286759e7cc14d9d0494eec67634825205b))
* ship a per-user Windows installer and Windows 11 Explorer command ([194c6a0](https://github.com/hat0uma/vima/commit/194c6a01c6f7eb657cf1f97a522bb572c681e15b))
* support buffer-backed browser panes, hide mode, and focus escape ([#4](https://github.com/hat0uma/vima/issues/4)) ([d8082c5](https://github.com/hat0uma/vima/commit/d8082c5c5b92dfeb36ed7579bd98ce17138acd54))
* time key presses after startup and compare PR builds in CI ([c0857ac](https://github.com/hat0uma/vima/commit/c0857ac20f7c693f785576627d4a3e92ec6150d1))


### Bug Fixes

* **browser:** close embedded and hidden WebViews on Neovim restart ([0d6443a](https://github.com/hat0uma/vima/commit/0d6443a2636536a376511a3e7fcbc2d41ea0b30d))
* give a local Neovim overlapped stdio pipes ([0248fb6](https://github.com/hat0uma/vima/commit/0248fb647673163ca00a20dfe0f74cac44af9b84))
* inset embedded browser panes below Neovim winbar ([2288a42](https://github.com/hat0uma/vima/commit/2288a426338283c9a32a8faf8f13440fc086a460))
* keep detached browser windows in front and open target=_blank links in pane ([2288a42](https://github.com/hat0uma/vima/commit/2288a426338283c9a32a8faf8f13440fc086a460))
* **renderer:** scale undercurl wave with cell metrics and render smooth spans ([0b6d514](https://github.com/hat0uma/vima/commit/0b6d514c4be392a4caf955dcd1b5e7bdafec4c7e))

## [0.7.0](https://github.com/hat0uma/vima/compare/v0.6.1...v0.7.0) (2026-12-20)


### Features

* **renderer:** synchronize Neovim multicursors and guicursor blinking ([50a8472](https://github.com/hat0uma/vima/commit/50a847286759e7cc14d9d0494eec67634825205b))

## [0.6.1](https://github.com/hat0uma/vima/compare/v0.6.0...v0.6.1) (2026-12-19)


### Bug Fixes

* **renderer:** scale undercurl wave with cell metrics and render smooth spans ([0b6d514](https://github.com/hat0uma/vima/commit/0b6d514c4be392a4caf955dcd1b5e7bdafec4c7e))

## [0.6.0](https://github.com/hat0uma/vima/compare/v0.5.0...v0.6.0) (2026-12-19)


### Features

* **browser:** close the focused standalone WebView with Ctrl+W ([277d0f8](https://github.com/hat0uma/vima/commit/277d0f89becd67e3031ef2a773490ece8ef855b8))


### Bug Fixes

* **browser:** close embedded and hidden WebViews on Neovim restart ([0d6443a](https://github.com/hat0uma/vima/commit/0d6443a2636536a376511a3e7fcbc2d41ea0b30d))

## [0.5.0](https://github.com/hat0uma/vima/compare/v0.4.0...v0.5.0) (2026-12-19)


### Features

* time key presses after startup and compare PR builds in CI ([c0857ac](https://github.com/hat0uma/vima/commit/c0857ac20f7c693f785576627d4a3e92ec6150d1))


### Bug Fixes

* give a local Neovim overlapped stdio pipes ([0248fb6](https://github.com/hat0uma/vima/commit/0248fb647673163ca00a20dfe0f74cac44af9b84))

## [0.4.0](https://github.com/hat0uma/vima/compare/v0.3.0...v0.4.0) (2026-12-16)


### Features

* add browser focus border, blur/scroll/zoom actions, and history state ([2288a42](https://github.com/hat0uma/vima/commit/2288a426338283c9a32a8faf8f13440fc086a460))
* add browser link-hint host commands and overlay badges ([2288a42](https://github.com/hat0uma/vima/commit/2288a426338283c9a32a8faf8f13440fc086a460))
* add browser.hints() Vimium-style link hints Lua API and tests ([2288a42](https://github.com/hat0uma/vima/commit/2288a426338283c9a32a8faf8f13440fc086a460))
* add EmmyLua type annotations to Lua SDK modules ([2288a42](https://github.com/hat0uma/vima/commit/2288a426338283c9a32a8faf8f13440fc086a460))
* add top/bottom jump scrolling to browser scroll API ([2288a42](https://github.com/hat0uma/vima/commit/2288a426338283c9a32a8faf8f13440fc086a460))
* enhance browser UX with link hints, scroll/zoom APIs, and focus indicator ([#5](https://github.com/hat0uma/vima/issues/5)) ([8011f18](https://github.com/hat0uma/vima/commit/8011f18ec1e5e87399bb4a53552bdf47538d2a27))
* expose browser focus/scroll/zoom Lua APIs and proxy-buffer pane defaults ([2288a42](https://github.com/hat0uma/vima/commit/2288a426338283c9a32a8faf8f13440fc086a460))


### Bug Fixes

* inset embedded browser panes below Neovim winbar ([2288a42](https://github.com/hat0uma/vima/commit/2288a426338283c9a32a8faf8f13440fc086a460))
* keep detached browser windows in front and open target=_blank links in pane ([2288a42](https://github.com/hat0uma/vima/commit/2288a426338283c9a32a8faf8f13440fc086a460))

## [0.3.0](https://github.com/hat0uma/vima/compare/v0.2.0...v0.3.0) (2026-12-16)


### Features

* add an optional user PATH entry to the Windows installer ([6f54da7](https://github.com/hat0uma/vima/commit/6f54da79fc537cbdce3ef4360e1523be9ab83a7d))
* register Vima in Windows Open With for text and source files ([c7f36f4](https://github.com/hat0uma/vima/commit/c7f36f42f1a123cda1e59f21b67f0c8400091296))
* support buffer-backed browser panes, hide mode, and focus escape ([#4](https://github.com/hat0uma/vima/issues/4)) ([d8082c5](https://github.com/hat0uma/vima/commit/d8082c5c5b92dfeb36ed7579bd98ce17138acd54))

## [0.2.0](https://github.com/hat0uma/vima/compare/v0.1.0...v0.2.0) (2026-12-16)


### Features

* add Explorer context menu registration to the Windows package ([91ca50d](https://github.com/hat0uma/vima/commit/91ca50d502f0e032cb6ad332bf7ebf93213c955c))
* ship a per-user Windows installer and Windows 11 Explorer command ([194c6a0](https://github.com/hat0uma/vima/commit/194c6a01c6f7eb657cf1f97a522bb572c681e15b))

## 0.1.0 (2026-12-16)


### Features

* automate Vima Windows releases with Release Please ([585a66d](https://github.com/hat0uma/vima/commit/585a66d2077e0fc9d74da6af594501576bf2507c))
