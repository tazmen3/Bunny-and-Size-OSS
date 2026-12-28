# Bunny and Size

Bunny and Size analyzes storage on Ubuntu and Windows: local drives, network shares, Synology NAS and Dropbox. Explore folder sizes, find large or duplicate files, and reopen saved scans offline.

## Downloads

| Platform | Version | Download |
| --- | --- | --- |
| Windows 11 (x64) | **0.7.0** (stable) | [Download Windows ZIP](https://github.com/tazmen3/Bunny-and-Size-OSS/releases/download/v0.7.0/Bunny-and-Size-v0.7.0-windows-x86_64.zip) |
| Ubuntu 24.04 or later (x86_64) | **0.7.0** (stable) | [Download Ubuntu archive](https://github.com/tazmen3/Bunny-and-Size-OSS/releases/download/v0.7.0/Bunny-and-Size-v0.7.0-ubuntu-x86_64.tar.gz) |

[Release notes](RELEASE_NOTES.md) · [Notes de version](NOTES_DE_VERSION.md) · [SHA-256 checksums](https://github.com/tazmen3/Bunny-and-Size-OSS/releases/download/v0.7.0/SHA256SUMS) · [Source archive](https://github.com/tazmen3/Bunny-and-Size-OSS/releases/download/v0.7.0/Bunny-and-Size-v0.7.0-source.tar.gz) · [Build provenance](https://github.com/tazmen3/Bunny-and-Size-OSS/releases/download/v0.7.0/PROVENANCE.json)

## Run the app

Extract the entire archive before launching the app.

- **Ubuntu**. Run `./bunny-and-size` from the extracted folder in an X11 or XWayland session. Dropbox and remembered Synology connections also require `libsecret-1-0` and an unlocked keyring.
- **Windows**. Before extracting, check the SHA-256 of the ZIP, then right-click it, choose **Properties**, tick **Unblock** and confirm with **OK**: this avoids the SmartScreen warning Windows can show for downloaded files. Leave SmartScreen and your antivirus on. Then open `bunny-and-size.exe` from the extracted folder. The app requires the x64 Visual C++ runtime. The Windows executables are unsigned. [Microsoft Visual C++ Redistributable](https://aka.ms/vc14/vc_redist.x64.exe)

For the command line, run `bunny-and-size-cli --help`. It now includes the inventory commands.

[Windows distribution details](CODE_SIGNING.md) · [Build from source](docs/BUILDING.md)

## Licenses

The original code is licensed under Apache-2.0. The adapted artwork is licensed under CC BY-SA 4.0. The desktop binaries use Slint under its Royalty-free 2.0 license. Third-party components retain their own licenses. [Apache-2.0 license](LICENSE) · [Third-party licenses and attribution](docs/LICENSING.md)
