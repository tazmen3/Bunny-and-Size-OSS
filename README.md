# Bunny and Size

Bunny and Size analyzes local storage on Ubuntu and Windows. Explore folder sizes, find large or duplicate files, and reopen saved scans offline.

## Downloads

| Platform | Version | Download |
| --- | --- | --- |
| Windows 11 (x64) | **0.6 RC2** (prerelease) | [Download Windows ZIP](https://github.com/tazmen3/Bunny-and-Size-OSS/releases/download/v0.6.0-rc.2/Bunny-and-Size-v0.6.0-rc.2-windows-x86_64.zip) |
| Ubuntu 24.04 (x86_64) | **0.5.0** (stable) | [Download Ubuntu archive](https://github.com/tazmen3/Bunny-and-Size-OSS/releases/download/v0.5.0/Bunny-and-Size-v0.5.0-ubuntu-x86_64.tar.gz) |

**Windows 0.6 RC2** · [Release notes](https://github.com/tazmen3/Bunny-and-Size-OSS/releases/tag/v0.6.0-rc.2) · [SHA-256 checksums](https://github.com/tazmen3/Bunny-and-Size-OSS/releases/download/v0.6.0-rc.2/SHA256SUMS)

**Stable 0.5.0** · [Windows ZIP](https://github.com/tazmen3/Bunny-and-Size-OSS/releases/download/v0.5.0/Bunny-and-Size-v0.5.0-windows-x86_64.zip) · [Source archive](https://github.com/tazmen3/Bunny-and-Size-OSS/releases/download/v0.5.0/Bunny-and-Size-v0.5.0-source.tar.gz) · [Release notes](https://github.com/tazmen3/Bunny-and-Size-OSS/releases/tag/v0.5.0) · [SHA-256 checksums](https://github.com/tazmen3/Bunny-and-Size-OSS/releases/download/v0.5.0/SHA256SUMS) · [Build provenance](https://github.com/tazmen3/Bunny-and-Size-OSS/releases/download/v0.5.0/PROVENANCE.json)

## Run the app

Extract the entire archive before launching the app.

- **Ubuntu**. Run `./bunny-and-size` from the extracted folder in an X11 or XWayland session.
- **Windows**. Open `bunny-and-size.exe` from the extracted folder. The app requires the x64 Visual C++ runtime. The Windows executables are unsigned. [Microsoft Visual C++ Redistributable](https://aka.ms/vc14/vc_redist.x64.exe)

In Windows 0.6 RC2, use `bunny-and-size-cli.exe --help` for command-line and inventory commands. Version 0.5.0 also includes `sortsize` and uses `bunny-and-size-inventory-cli` for inventory commands.

[Windows distribution details](CODE_SIGNING.md) · [Build from source](docs/BUILDING.md)

## Licenses

The original code is licensed under Apache-2.0. The adapted artwork is licensed under CC BY-SA 4.0. The desktop binaries use Slint under its Royalty-free 2.0 license. Third-party components retain their own licenses. [Apache-2.0 license](LICENSE) · [Third-party licenses and attribution](docs/LICENSING.md)
