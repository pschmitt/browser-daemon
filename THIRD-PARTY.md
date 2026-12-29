# Third-party notices

## Hermes Agent logo

The Hermes mark in the dashboard (`hermes` in `assets/common.js`) is the
"nous-girl" mono icon from [NousResearch/hermes-agent](https://github.com/NousResearch/hermes-agent)
(`apps/bootstrap-installer/src-tauri/icons/icon.icon/Assets/mono.png`), downscaled
to 48 px. The project is MIT-licensed, Copyright (c) 2025 Nous Research.
The mark is used only to identify the Hermes agent.

## SingleFile

Saving a page (**Save page**, `browser_save_page`) runs the page script of [SingleFile](https://github.com/gildas-lormeau/SingleFile),
Copyright Gildas Lormeau and contributors, licensed under AGPL-3.0-or-later. It is not
part of this repository or of the binary: `nix/single-file.nix` takes it, unmodified,
from the npm package [`single-file-cli`](https://github.com/gildas-lormeau/single-file-cli)
into a store path of its own, with its license, and the daemon reads it at run time. The menu icon is drawn after SingleFile's.
