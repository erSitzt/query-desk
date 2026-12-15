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
| macOS (Apple silicon and Intel) | `QueryDesk-macos-universal.zip` | Unzip and move *Query Desk* to Applications. The app isn't notarized, so the first time, right-click it and choose **Open**. |
| Windows 10/11 (64-bit) | `QueryDesk-windows-x64.zip` | Unzip and run *Query Desk.exe*. If SmartScreen warns you, choose **More info › Run anyway**. |
| Linux (64-bit) | `QueryDesk-linux-x64.tar.gz` | Unpack and run `./query-desk`. It needs `libgssapi_krb5` (package `libkrb5-3` or `krb5-libs`). |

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
