# Multiple Universe Server

[Server guide](https://nekobyran.github.io/multiple-universe-server/server/) · [Core-chan model](https://nekobyran.github.io/multiple-universe-server/model/) · [Releases](https://github.com/nekobyran/multiple-universe-server/releases)

A community-maintained Rust game server. The source is public, but **commercial use is prohibited**. Players may voluntarily support an independent server operator personally. Such support must not be collected in the project's name or exchanged for access or privileges. See [LICENSE](LICENSE) for the full terms.

## One-command Linux installation

The installer supports x86_64 Linux and runs as an ordinary user. It requires Bash, curl, tar, gzip, sed, awk, and common GNU utilities. Root, Docker, Rust, and systemd are not required. It downloads the latest official release from this repository, extracts it into the user's home directory, starts the game server, and checks three TCP ports and the lobby health endpoint.

```bash
curl -fsSL https://github.com/nekobyran/multiple-universe-server/releases/latest/download/install.sh -o astracraft-install.sh && bash astracraft-install.sh
```

On initial installation, the server is accessible only from the local machine. The default authentication, login, game, and lobby ports are 31000, 31001, 31002, and 31004 respectively. When adding the server in a compatible client, enter the host address and authentication port. To let friends on the LAN connect, explicitly specify the host's LAN address during installation. Replace the example address with your own.

```bash
bash astracraft-install.sh install --external-address 192.168.1.20
```

This option listens on all IPv4 interfaces and advertises the specified address. Use it only on trusted networks. The installer does not change the firewall, automatically enable the management panel, or create a default administrator password. Do not expose an unhardened service directly to the public internet.

## Operations

```bash
bash astracraft-install.sh status
bash astracraft-install.sh health
bash astracraft-install.sh logs
bash astracraft-install.sh stop
bash astracraft-install.sh start
bash astracraft-install.sh restart
bash astracraft-install.sh update
```

The default directory is `~/.local/share/astracraft2-server`. If `XDG_DATA_HOME` is set, the installer uses `astracraft2-server` under that directory instead. Configuration is stored in `app/config.json`, the database in `data/players.sqlite`, and logs in `logs/server.log`. Stop the service before backing up the entire installation directory. Updates preserve the database, existing configuration, and lobby settings while replacing other bundled files in the application directory. Do not store your own resources in the application directory. After rebooting the machine, use `start` to start the service again.

Use `--dir` to select a separate directory, and pass the same option to subsequent commands. Set `ASTRACRAFT_BASE_PORT=32000` during initial installation to change the four ports to 32000, 32001, 32002, and 32004. For offline installation, download the script and archive from the release page, then run the following command in their directory.

```bash
bash install.sh --archive ./astracraft2-server-linux-x86_64.tar.gz
```

## Public release scope

This repository distributes only the server. It includes local SQLite storage, account and lobby services, room and combat logic, independently written basic example configuration, and a practice arena. It does not include the original game client, official maps, audio, textures, official accounts, or saved data from other servers. The examples use simplified block geometry, movement parameters, and a custom flat arena. Maps and visible modules in different clients may not match the examples. Complete stages, seasons, shops, maps, and a management frontend are not included. A successful server start does not establish that every game mode works.

## Building from source

Use Rust 1.97 or a compatible toolchain. Run the following commands from the repository root. The default configuration directory can be used to start the server locally. The build uses the project's internal binary name, while the release archive names it `server`.

```bash
cargo build --release --locked --manifest-path server/Cargo.toml
server/target/release/astracraft-original-server serve server/defaults/config.json
```

If connecting other data in a private environment, use only inputs you are authorized to use. Some tables are compiled into the program using Rust's `include` macro and require a rebuild after changes. Third-party licenses and notices are in [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt). This project is not affiliated with or authorized to operate by the original game publisher.

## Registration invitations and multiplayer protections

Self-hosted servers can disable public registration in login settings. Existing accounts can still log in, while new accounts require a single-use registration invitation code issued by the server operator. Login invitation codes are a separate setting and cannot replace registration codes.

The management API requires content-management permission. Send a POST request to `/api/admin/registration-invites` to issue a code, use GET to inspect its usage, and send DELETE to `/api/admin/registration-invites/{id}` to revoke an unused code. Save issued codes privately and do not post them in public repositories or logs. The one-command installer does not automatically expose the management API.

The server limits concurrent connections per listening port, applies handshake and write timeouts, limits queued messages, and checks horizontal movement in the character lobby against server time. The network layer batches ready messages in order. These measures do not provide complete anti-cheat protection. Operators must still secure management access and back up data regularly.

## LAN discovery

After running `install --external-address` with a LAN IPv4 address, the server responds to LAN searches over UDP 31004. The room list continues to use TCP. Players select “同网搜服” in the client's server settings, check the address and authentication port, and then save. If multiple servers are found, select “下一个” to see the next one. Broadcast discovery is not enabled for the default loopback address, domain names, or public addresses. Enter the server address manually if the network isolates devices or does not forward broadcasts.
