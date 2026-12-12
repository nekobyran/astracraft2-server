# Astracraft2 Server

社区维护的 Rust 游戏服务器。源码公开，**禁止商业使用**。玩家可以自愿赞助独立服主本人，不能以本项目名义收款，也不能换取入服资格或特权。完整条款见 [LICENSE](LICENSE)。

## Linux 一键安装

适用于 x86_64 Linux，使用普通用户，需要 Bash、curl、tar、gzip、sed、awk 和常用 GNU 工具。不需要 root、Docker、Rust 或 systemd。安装器下载同仓库最新正式发行包，在用户目录解压，启动游戏服务器并检查三个 TCP 端口与大厅健康接口。

```bash
curl -fsSL https://github.com/nekobyran/astracraft2-server/releases/latest/download/install.sh -o astracraft-install.sh && bash astracraft-install.sh
```

首次安装仅本机可访问。默认认证、登录、游戏、大厅端口分别为 31000、31001、31002、31004。用兼容客户端添加服务器时填写主机地址和认证端口。要让局域网好友连接，可在安装时显式指定本机的局域网地址。将下面的地址换成自己的地址。

```bash
bash astracraft-install.sh install --external-address 192.168.1.20
```

该选项会在全部 IPv4 接口监听，公布指定地址。仅在可信网络中使用。安装器不改防火墙，不自动启用管理面板，也不创建默认管理员口令。不要将未经加固的服务直接暴露到公网。

## 运维

```bash
bash astracraft-install.sh status
bash astracraft-install.sh health
bash astracraft-install.sh logs
bash astracraft-install.sh stop
bash astracraft-install.sh start
bash astracraft-install.sh restart
bash astracraft-install.sh update
```

默认目录为 `~/.local/share/astracraft2-server`。若设置了 XDG_DATA_HOME，改用该目录下的 astracraft2-server。配置在 `app/config.json`，数据库在 `data/players.sqlite`，日志在 `logs/server.log`。停止服务后备份整个安装目录。更新会保留数据库、现有配置和大厅设置，替换应用目录中的其他内置文件。不要把自己的资源存进应用目录。重启机器后用 start 再次启动。

可通过 `--dir` 指定独立目录，后续命令沿用同一选项。首次安装时设置 `ASTRACRAFT_BASE_PORT=32000` 可将四个端口改为 32000、32001、32002、32004。离线安装可下载发行页的脚本和压缩包，在同一目录执行以下命令。

```bash
bash install.sh --archive ./astracraft2-server-linux-x86_64.tar.gz
```

## 公开版范围

本仓库只发布服务端，包含本地 SQLite 存储、账号与大厅服务、房间和战斗逻辑，以及独立编写的基础示例配置和练习场。它没有附带原游戏客户端、官方地图、音频、贴图、官方账号或其他服务器的存档。示例采用简化方块几何、运动参数和自制平面场地。不同客户端的地图和可见模块可能与示例不匹配。未附带完整的关卡、赛季、商店、地图或管理前端，不能以服务启动成功推断所有玩法可用。

## 从源码构建

使用 Rust 1.97 或兼容工具链。以下命令在仓库根目录执行，默认配置目录可直接用于本机启动。编译产物采用项目内部的二进制名称，发行压缩包将其命名为 server。

```bash
cargo build --release --locked --manifest-path server/Cargo.toml
server/target/release/astracraft-original-server serve server/defaults/config.json
```

如需在私有环境接入其他数据，请只使用自己有权使用的输入。部分表格通过 Rust 的 include 宏编译进程序，变更后需重新构建。第三方库的授权和声明见 [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt)。本项目与游戏原厂无隶属或授权运营关系。
