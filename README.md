# Query Desk

A fast, native desktop client for Microsoft SQL Server and Azure SQL, for macOS, Windows and Linux.

## Features

- **Object Explorer**: databases, tables, views, programmability, security (logins, users, roles, schemas), Query Store, SQL Server Agent jobs and maintenance plans
- **Query editor**: syntax colouring, IntelliSense, run the selection or the whole script, `GO` batches, SQLCMD mode (`:setvar`, `:connect`, `:r`, `:on error`, `!!`)
- **Results** in a grid or as text, with execution plans (estimated and actual)
- **Edit rows** directly in a table, like editing a spreadsheet
- **Properties windows** for the server, databases, tables, logins, users and roles, including permissions
- **Reports**: standard server and database reports, and Query Store reports with plan forcing
- **SQL Server Agent**: create, edit, start, stop and enable/disable jobs, and a Maintenance Plan wizard
- **Generate Scripts** (schema and data), **CSV import and export**
- **Registered servers** in groups. You can import a registered-servers export (`.regsrvr`) from SQL Server Management Studio.
- Sign-in with SQL logins, Windows logins (DOMAIN\user and password), single sign-on (Kerberos ticket on Mac/Linux, the logged-on account on Windows) and Microsoft Entra tokens
- Saved passwords go to the Keychain on Mac, Windows Credential Manager on Windows, or the system keyring on Linux.

## Download

Get the latest build from the **Releases** page:

| System | File | How to start |
|---|---|---|
| macOS (Apple silicon and Intel) | `QueryDesk-macos-universal.zip` | Unzip and move *Query Desk* to Applications. If macOS blocks it, that build isn't notarized: open **System Settings › Privacy & Security** and choose **Open Anyway**, which needs an administrator. |
| macOS, deployed with an MDM | `QueryDesk-macos-universal.pkg` | See [Deploying on Macs with an MDM](#deploying-on-macs-with-an-mdm). |
| Windows 10/11 (64-bit) | `QueryDesk-windows-x64.zip` | Unzip and run *Query Desk.exe*. If SmartScreen warns you, choose **More info › Run anyway**. |
| Linux (64-bit) | `QueryDesk-linux-x64.tar.gz` | Unpack and run `./query-desk`. It needs `libgssapi_krb5` (package `libkrb5-3` or `krb5-libs`). |

### Deploying on Macs with an MDM

`QueryDesk-macos-universal.pkg` installs *Query Desk* into `/Applications`, for Intune as a **macOS app (PKG)** or
any other MDM. The package isn't signed: an MDM installs it, a double-click in Finder is blocked. An app installed
this way starts without the *Open Anyway* step, even when it isn't notarized.

Without an MDM, a download in Terminal also avoids that step, because only browsers and other apps mark downloads
for that check:

```sh
mkdir -p ~/Applications && cd ~/Applications
curl -fLO https://github.com/erSitzt/query-desk/releases/latest/download/QueryDesk-macos-universal.zip
ditto -x -k QueryDesk-macos-universal.zip . && rm QueryDesk-macos-universal.zip
```

## Building from source

You need [Rust](https://rustup.rs) (stable).

```sh
cargo build --release
./target/release/query-desk
```

On Linux, install the development packages first (Debian/Ubuntu names):

```sh
sudo apt install pkg-config clang libclang-dev libkrb5-dev libdbus-1-dev \
  libxkbcommon-dev libwayland-dev libx11-dev libxcursor-dev libxrandr-dev libxi-dev libgl1-mesa-dev
```

To build without Kerberos single sign-on on Mac/Linux, use `cargo build --release --no-default-features`.

## Making a release

Push a version tag and GitHub Actions builds all three downloads and publishes the release:

```sh
git tag v0.1.0
git push origin v0.1.0
```

### Signing the Mac app

The Mac app is signed and notarized when the repository has these Actions secrets. Without them the release still builds, but macOS blocks the downloaded app until an administrator approves it.

| Secret | Value |
|---|---|
| `MACOS_CERTIFICATE_P12` | *Developer ID Application* certificate with its private key, exported from Keychain Access as `.p12`, base64-encoded |
| `MACOS_CERTIFICATE_PASSWORD` | Password of the `.p12` |
| `APPLE_API_KEY_P8` | App Store Connect team API key (`.p8`), base64-encoded |
| `APPLE_API_KEY_ID` | ID of that key |
| `APPLE_API_ISSUER_ID` | Issuer ID shown above the list of keys |

Both need a membership in the Apple Developer Program. To set a file as a secret:

```sh
base64 -i DeveloperID.p12 | gh secret set MACOS_CERTIFICATE_P12
```

To test signing without a release, start the **build** workflow by hand from the Actions tab.
