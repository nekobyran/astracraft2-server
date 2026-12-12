#!/usr/bin/env bash
set -eu
umask 077

RELEASE_ASSET='astracraft2-server-linux-x86_64.tar.gz'
DEFAULT_URL="https://github.com/nekobyran/astracraft2-server/releases/latest/download/$RELEASE_ASSET"

: "${HOME:?HOME 未设置}"
INSTALL_DIR=${ASTRACRAFT_INSTALL_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/astracraft2-server}
ARCHIVE_PATH=${ASTRACRAFT_SERVER_ARCHIVE:-}
RELEASE_URL=${ASTRACRAFT_SERVER_URL:-$DEFAULT_URL}
EXTERNAL_ADDRESS=${ASTRACRAFT_EXTERNAL_ADDRESS:-}
COMMAND=install
WORK_DIR=
STAGE_DIR=
ARCHIVE_FILE=
TMP_ROOT=${TMPDIR:-/tmp}
TMP_ROOT=${TMP_ROOT%/}

APP_DIR=
CONFIG_FILE=
BINARY=
LOBBY_FILE=
DATA_DIR=
PID_FILE=
LOG_FILE=
APP_NEXT=

usage() {
    cat <<EOF
用法:
  $0 [install] [选项]
  $0 start|stop|restart|status|health|logs

默认安装并启动。安装到当前用户目录，不需要 root，也不使用 systemd。
Release 资产:
  $DEFAULT_URL

命令:
  install             下载或使用本地压缩包，更新程序并启动；默认命令
  update              install 的别名
  start               启动已安装服务
  stop                停止服务
  restart             重启服务
  status              显示进程、配置和健康状态
  health              检查三个游戏 TCP 端口及大厅 /health
  logs                查看最近日志

选项:
  --external-address HOST  公开游戏服务：监听 0.0.0.0，并告诉客户端
                           连接 HOST；只改写这两个配置字段。管理面板不启动
  --archive PATH           使用本地 Release 压缩包
  --dir PATH               指定安装目录
  --url URL                覆盖 Release 下载地址
  -h, --help               显示帮助

环境变量:
  ASTRACRAFT_INSTALL_DIR       安装目录
  ASTRACRAFT_SERVER_ARCHIVE    本地 Release 压缩包
  ASTRACRAFT_SERVER_URL        Release 下载地址
  ASTRACRAFT_EXTERNAL_ADDRESS  安装或更新时公开的游戏地址

默认安装目录: $INSTALL_DIR
默认仅为 127.0.0.1 本机访问。更新保留 config.json、lobby.json 和 data 目录。
EOF
}

die() {
    printf '错误: %s\n' "$*" >&2
    exit 1
}

warn() {
    printf '提示: %s\n' "$*" >&2
}

say() {
    printf '%s\n' "$*"
}

cleanup_work() {
    [ -n "${WORK_DIR:-}" ] && [ -e "$WORK_DIR" ] || return 0
    case "$WORK_DIR" in
        "$TMP_ROOT"/astracraft2-install.*) rm -rf -- "$WORK_DIR" ;;
        *) warn "未清理非预期临时目录: $WORK_DIR" ;;
    esac
}
trap cleanup_work EXIT

require_user() {
    [ "$(id -u)" -ne 0 ] || die '请使用普通用户运行，不要使用 sudo 或 root。'
    [ "$(uname -s)" = Linux ] || die '此脚本只支持 Linux。'
    case "$(uname -m)" in
        x86_64|amd64) ;;
        *) die "只支持 Linux x86_64，当前架构为 $(uname -m)。" ;;
    esac
}

resolve_install_root() {
    create=$1
    case "$INSTALL_DIR" in
        /*) ;;
        *) INSTALL_DIR="$PWD/$INSTALL_DIR" ;;
    esac
    if [ "$create" -eq 1 ]; then
        mkdir -p "$INSTALL_DIR" || die "无法创建安装目录: $INSTALL_DIR"
    fi
    [ -d "$INSTALL_DIR" ] || die "安装目录不存在: $INSTALL_DIR"
    INSTALL_DIR=$(cd "$INSTALL_DIR" && pwd -P) || die "无法解析安装目录: $INSTALL_DIR"
    [ "$INSTALL_DIR" != / ] || die '拒绝以根目录作为安装目录。'

    APP_DIR="$INSTALL_DIR/app"
    CONFIG_FILE="$APP_DIR/config.json"
    BINARY="$APP_DIR/server"
    LOBBY_FILE="$APP_DIR/lobby.json"
    DATA_DIR="$INSTALL_DIR/data"
    PID_FILE="$INSTALL_DIR/run/server.pid"
    LOG_FILE="$INSTALL_DIR/logs/server.log"
    APP_NEXT="$INSTALL_DIR/app.next"
}

safe_remove_under_install() {
    target=$1
    [ -e "$target" ] || return 0
    [ -d "$target" ] && [ ! -L "$target" ] && [ "$(realpath -e -- "$target")" = "$target" ] ||
        die '无法确认安装子目录的实际路径。'
    [ -f "$target/.astracraft-managed" ] || die '目录不是本安装器创建，拒绝移除。'
    [ -n "$target" ] || die '拒绝删除空路径。'
    [ "$target" != "$INSTALL_DIR" ] || die '拒绝删除整个安装目录。'
    case "$target" in
        "$INSTALL_DIR"/*) ;;
        *) die "拒绝删除安装目录之外的路径: $target" ;;
    esac
    case "$target" in
        */../*|*/..) die "拒绝删除含 .. 的路径: $target" ;;
    esac
    rm -rf -- "$target"
}

json_string() {
    sed -n 's/.*"'"$1"'"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$2" | head -n 1
}

json_number() {
    sed -n 's/.*"'"$1"'"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$2" | head -n 1
}

config_has_key() {
    grep -q "\"$1\"[[:space:]]*:" "$2"
}

set_json_string() {
    file=$1
    key=$2
    value=$3
    config_has_key "$key" "$file" || die "配置缺少字段: $key"
    temp="$file.tmp.$$"
    sed "s|\"$key\"[[:space:]]*:[[:space:]]*\"[^\"]*\"|\"$key\": \"$value\"|" "$file" >"$temp"
    mv "$temp" "$file"
}

is_port() {
    case "$1" in
        ''|*[!0-9]*) return 1 ;;
    esac
    [ "$1" -ge 1 ] && [ "$1" -le 65535 ]
}

load_config() {
    config=$1
    [ -f "$config" ] || return 1
    BIND_IP=$(json_string bind_ip "$config")
    ADVERTISED_IP=$(json_string advertised_ip "$config")
    WORLD_PATH=$(json_string world_path "$config")
    DB_PATH=$(json_string db_path "$config")
    AUTH_PORT=$(json_number auth_port "$config")
    LOGIN_PORT=$(json_number login_port "$config")
    GAME_PORT=$(json_number game_port "$config")
    LOBBY_PORT=$(json_number lobby_port "$config")
    [ -n "$BIND_IP" ] || return 1
    [ -n "$ADVERTISED_IP" ] || return 1
    [ -n "$WORLD_PATH" ] || return 1
    [ -n "$DB_PATH" ] || return 1
    is_port "$AUTH_PORT" || return 1
    is_port "$LOGIN_PORT" || return 1
    is_port "$GAME_PORT" || return 1
    is_port "$LOBBY_PORT" || return 1
    case "$BIND_IP" in
        0.0.0.0) HEALTH_HOST=127.0.0.1 ;;
        ::) HEALTH_HOST=::1 ;;
        *) HEALTH_HOST=$BIND_IP ;;
    esac
    return 0
}

resolve_config_path() {
    case "$1" in
        /*) printf '%s' "$1" ;;
        *) printf '%s/%s' "$APP_DIR" "$1" ;;
    esac
}

validate_static_assets() {
    config=$1
    app_dir=$2
    for key in catalog_path starter_blueprint_path trial_catalog_path combat_catalog_path; do
        value=$(json_string "$key" "$config")
        [ -n "$value" ] || return 1
        case "$value" in
            /*) path=$value ;;
            *) path="$app_dir/$value" ;;
        esac
        [ -f "$path" ] || return 1
    done
    for key in scene_ground_path scene_triangles_path; do
        value=$(json_string "$key" "$config")
        [ -n "$value" ] || continue
        case "$value" in
            /*) path=$value ;;
            *) path="$app_dir/$value" ;;
        esac
        [ -f "$path" ] || return 1
    done
    value=$(json_string world_path "$config")
    [ -n "$value" ] || return 1
    case "$value" in
        /*) path=$value ;;
        *) path="$app_dir/$value" ;;
    esac
    [ -f "$path" ]
}

validate_app_tree() {
    app_dir=$1
    [ -f "$app_dir/server" ] || return 1
    [ -f "$app_dir/config.json" ] || return 1
    [ -f "$app_dir/lobby.json" ] || return 1
    load_config "$app_dir/config.json" || return 1
    validate_static_assets "$app_dir/config.json" "$app_dir" || return 1
}

pid_is_server() {
    pid=$1
    case "$pid" in
        ''|*[!0-9]*) return 1 ;;
    esac
    kill -0 "$pid" 2>/dev/null || return 1
    [ -r "/proc/$pid/cmdline" ] || return 1
    IFS= read -r -d '' first_arg 2>/dev/null <"/proc/$pid/cmdline" || return 1
    [ "$first_arg" = "$BINARY" ]
}

running_pid() {
    [ -f "$PID_FILE" ] || return 1
    pid=$(cat "$PID_FILE")
    pid_is_server "$pid" || return 1
    printf '%s' "$pid"
}

tcp_health() {
    timeout_seconds=$3
    if command -v timeout >/dev/null 2>&1; then
        timeout "$timeout_seconds" bash -c 'exec 3<>"/dev/tcp/$1/$2"' _ "$1" "$2" >/dev/null 2>&1
    else
        (exec 3<>"/dev/tcp/$1/$2") >/dev/null 2>&1
    fi
}

http_health() {
    host=$1
    port=$2
    if ! exec 3<>"/dev/tcp/$host/$port" 2>/dev/null; then
        return 1
    fi
    if ! printf 'GET /health HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n\r\n' >&3; then
        exec 3>&-
        return 1
    fi
    if ! IFS= read -r -t 4 line <&3; then
        exec 3>&-
        return 1
    fi
    line=${line%$'\r'}
    case "$line" in
        HTTP/*" 200"*) ;;
        *)
            exec 3>&-
            return 1
            ;;
    esac
    ready=0
    lines=0
    while IFS= read -r -t 1 line <&3 || [ -n "$line" ]; do
        line=${line%$'\r'}
        case "$line" in
            *'"status"'*'"ready"'*)
                ready=1
                break
                ;;
        esac
        lines=$((lines + 1))
        [ "$lines" -lt 20 ] || break
    done
    exec 3>&-
    [ "$ready" -eq 1 ]
}

health_quiet() {
    running_pid >/dev/null || return 1
    load_config "$CONFIG_FILE" || return 1
    tcp_health "$HEALTH_HOST" "$AUTH_PORT" 2 || return 1
    tcp_health "$HEALTH_HOST" "$LOGIN_PORT" 2 || return 1
    tcp_health "$HEALTH_HOST" "$GAME_PORT" 2 || return 1
    tcp_health "$HEALTH_HOST" "$LOBBY_PORT" 2 || return 1
    http_health "$HEALTH_HOST" "$LOBBY_PORT"
}

health_command() {
    if ! pid=$(running_pid); then
        say '服务未运行。'
        return 1
    fi
    if ! load_config "$CONFIG_FILE"; then
        say "配置无效或健康端口未启用: $CONFIG_FILE"
        return 1
    fi
    say "进程 PID: $pid"
    for check in "auth:$AUTH_PORT" "login:$LOGIN_PORT" "game:$GAME_PORT" "lobby:$LOBBY_PORT"; do
        name=${check%%:*}
        port=${check#*:}
        if tcp_health "$HEALTH_HOST" "$port" 2; then
            say "TCP $name: 正常 ($HEALTH_HOST:$port)"
        else
            say "TCP $name: 失败 ($HEALTH_HOST:$port)"
            return 1
        fi
    done
    if http_health "$HEALTH_HOST" "$LOBBY_PORT"; then
        say 'HTTP /health: ready'
    else
        say 'HTTP /health: 失败，服务尚未就绪'
        return 1
    fi
    return 0
}

ensure_runtime_dirs() {
    mkdir -p "$DATA_DIR" "$INSTALL_DIR/logs" "$INSTALL_DIR/run"
    chmod 700 "$DATA_DIR" "$INSTALL_DIR/logs" "$INSTALL_DIR/run"
}

start_service() {
    [ -f "$BINARY" ] || die "未找到服务端程序: $BINARY"
    [ -f "$CONFIG_FILE" ] || die "未找到配置: $CONFIG_FILE"
    load_config "$CONFIG_FILE" || die "配置缺少必需字段，或 lobby_port 未启用: $CONFIG_FILE"
    ensure_runtime_dirs

    if pid=$(running_pid); then
        say "服务已运行，PID $pid。"
        health_command || return 1
        return 0
    fi
    rm -f "$PID_FILE" "$PID_FILE.tmp"

    (
        cd "$APP_DIR"
        nohup "$BINARY" serve "$CONFIG_FILE" >>"$LOG_FILE" 2>&1 </dev/null &
        printf '%s\n' "$!" >"$PID_FILE.tmp"
    )
    mv "$PID_FILE.tmp" "$PID_FILE"
    pid=$(cat "$PID_FILE")

    waited=0
    while [ "$waited" -lt 30 ]; do
        if ! pid_is_server "$pid"; then
            say '服务进程已退出。'
            tail -n 40 "$LOG_FILE" 2>/dev/null || true
            rm -f "$PID_FILE"
            return 1
        fi
        if health_quiet; then
            say "服务已启动，PID $pid。"
            say "公开地址: $ADVERTISED_IP"
            say "游戏端口: $AUTH_PORT/$LOGIN_PORT/$GAME_PORT，大厅: $LOBBY_PORT"
            say "配置: $CONFIG_FILE"
            say "数据库: $(resolve_config_path "$DB_PATH")"
            say "日志: $LOG_FILE"
            say '管理面板: 未启动'
            return 0
        fi
        sleep 1
        waited=$((waited + 1))
    done

    say '30 秒内未通过端口与 /health 检查。'
    tail -n 40 "$LOG_FILE" 2>/dev/null || true
    return 1
}

stop_service() {
    if ! pid=$(running_pid); then
        rm -f "$PID_FILE"
        say '服务已停止。'
        return 0
    fi
    kill -TERM "$pid" 2>/dev/null || die "无法停止 PID $pid。"
    waited=0
    while pid_is_server "$pid"; do
        if [ "$waited" -ge 40 ]; then
            kill -KILL "$pid" 2>/dev/null || true
            break
        fi
        sleep 0.25
        waited=$((waited + 1))
    done
    rm -f "$PID_FILE"
    say "服务已停止，PID $pid。"
}

restart_service() {
    stop_service
    start_service
}

status_service() {
    say "安装目录: $INSTALL_DIR"
    say "配置文件: $CONFIG_FILE"
    if pid=$(running_pid); then
        say "进程: 运行中，PID $pid"
        if health_quiet; then
            say '健康: ready'
            return 0
        fi
        say '健康: 异常'
        return 1
    fi
    say '进程: 未运行'
    return 3
}

ensure_work_dir() {
    if [ -z "$WORK_DIR" ]; then
        WORK_DIR=$(mktemp -d "$TMP_ROOT/astracraft2-install.XXXXXX") ||
            die '无法创建临时目录。'
    fi
}

download_archive() {
    if [ -n "$ARCHIVE_PATH" ]; then
        case "$ARCHIVE_PATH" in
            /*) ARCHIVE_FILE=$ARCHIVE_PATH ;;
            *) ARCHIVE_FILE="$PWD/$ARCHIVE_PATH" ;;
        esac
        [ -f "$ARCHIVE_FILE" ] || die "本地压缩包不存在: $ARCHIVE_FILE"
        return 0
    fi

    ensure_work_dir
    ARCHIVE_FILE="$WORK_DIR/$RELEASE_ASSET"
    say "下载: $RELEASE_URL"
    if command -v curl >/dev/null 2>&1; then
        curl --fail --location --retry 2 --output "$ARCHIVE_FILE" "$RELEASE_URL" ||
            die 'Release 下载失败。'
    elif command -v wget >/dev/null 2>&1; then
        wget -O "$ARCHIVE_FILE" "$RELEASE_URL" || die 'Release 下载失败。'
    else
        die '需要 curl 或 wget 下载 Release，或通过 ASTRACRAFT_SERVER_ARCHIVE 指定本地压缩包。'
    fi
    [ -s "$ARCHIVE_FILE" ] || die '下载的压缩包为空。'
}

extract_archive() {
    ensure_work_dir
    STAGE_DIR="$WORK_DIR/package"
    mkdir "$STAGE_DIR"
    entries="$WORK_DIR/entries.txt"
    tar -tzf "$ARCHIVE_FILE" >"$entries" || die '无法读取 Release 压缩包。'
    while IFS= read -r raw_entry; do
        entry=${raw_entry#./}
        [ -n "$entry" ] || continue
        case "$entry" in
            /*) die "压缩包包含不安全路径: $raw_entry" ;;
        esac
        case "/$entry/" in
            */../*) die "压缩包包含路径穿越: $raw_entry" ;;
        esac
    done <"$entries"
    tar -xzf "$ARCHIVE_FILE" -C "$STAGE_DIR" --no-same-owner ||
        die '解压 Release 失败。'
    [ -f "$STAGE_DIR/server" ] || die 'Release 解压根目录缺少 server。'
    [ -f "$STAGE_DIR/config.json" ] || die 'Release 解压根目录缺少 config.json。'
    [ -f "$STAGE_DIR/lobby.json" ] || die 'Release 解压根目录缺少 lobby.json。'
    [ ! -L "$STAGE_DIR/server" ] || die 'Release 的 server 不能是符号链接。'
}

prepare_app_next() {
    safe_remove_under_install "$APP_NEXT"
    mkdir -m 700 "$APP_NEXT"
    touch "$APP_NEXT/.astracraft-managed"
    cp -a "$STAGE_DIR/." "$APP_NEXT/"
    chmod 700 "$APP_NEXT/server"

    if [ -f "$CONFIG_FILE" ]; then
        cp -p "$CONFIG_FILE" "$APP_NEXT/config.json"
        if [ -n "$EXTERNAL_ADDRESS" ]; then
            set_json_string "$APP_NEXT/config.json" bind_ip 0.0.0.0
            set_json_string "$APP_NEXT/config.json" advertised_ip "$EXTERNAL_ADDRESS"
            say "已将游戏服务地址改为 $EXTERNAL_ADDRESS；其余配置和用户数据保留。"
        fi
    else
        if [ -n "$EXTERNAL_ADDRESS" ]; then
            fresh_bind=0.0.0.0
            fresh_advertised=$EXTERNAL_ADDRESS
        else
            fresh_bind=127.0.0.1
            fresh_advertised=127.0.0.1
        fi
        set_json_string "$APP_NEXT/config.json" bind_ip "$fresh_bind"
        set_json_string "$APP_NEXT/config.json" advertised_ip "$fresh_advertised"
        set_json_string "$APP_NEXT/config.json" db_path ../data/players.sqlite
        if [ -n "${ASTRACRAFT_BASE_PORT:-}" ]; then
            is_port "$ASTRACRAFT_BASE_PORT" && [ "$ASTRACRAFT_BASE_PORT" -le 65531 ] ||
                die '首次安装指定的端口范围无效。'
            for entry in auth_port:0 login_port:1 game_port:2 lobby_port:4; do
                key=${entry%:*}
                port=$((ASTRACRAFT_BASE_PORT + ${entry#*:}))
                sed -i -E "s/(\"$key\"[[:space:]]*:[[:space:]]*)[0-9]+/\1$port/" "$APP_NEXT/config.json"
            done
        fi
        chmod 600 "$APP_NEXT/config.json"
        say '已生成首次安装配置。'
    fi

    if [ -f "$LOBBY_FILE" ]; then
        cp -p "$LOBBY_FILE" "$APP_NEXT/lobby.json"
    fi
    chmod 600 "$APP_NEXT/config.json" "$APP_NEXT/lobby.json"

    if ! validate_app_tree "$APP_NEXT"; then
        safe_remove_under_install "$APP_NEXT"
        die 'Release 配置引用的数据文件不完整或 lobby_port 无效。'
    fi
}

install_server() {
    download_archive
    extract_archive
    prepare_app_next

    if [ -e "$APP_DIR" ] && { [ -L "$APP_DIR" ] || [ ! -f "$APP_DIR/.astracraft-managed" ]; }; then
        die '已有目录未由本安装器管理，拒绝替换。'
    fi
    if running_pid >/dev/null; then
        stop_service
    fi
    previous="$INSTALL_DIR/app.previous"
    safe_remove_under_install "$previous"
    if [ -d "$APP_DIR" ]; then mv "$APP_DIR" "$previous"; fi
    mv "$APP_NEXT" "$APP_DIR"
    if ! start_service; then
        stop_service
        if [ -d "$previous" ]; then
            mv "$APP_DIR" "$APP_NEXT"
            mv "$previous" "$APP_DIR"
            start_service
        fi
        die '新版本未通过启动检查。'
    fi
}

validate_external_address() {
    [ -z "$EXTERNAL_ADDRESS" ] && return 0
    case "$EXTERNAL_ADDRESS" in
        *[!A-Za-z0-9.-]*) die '外部游戏地址只能包含字母、数字、点和连字符。' ;;
    esac
}

main() {
    while [ "$#" -gt 0 ]; do
        case "$1" in
            install|update|start|stop|restart|status|health|logs)
                COMMAND=$1
                ;;
            --external-address)
                [ "$#" -ge 2 ] || die '--external-address 需要地址。'
                EXTERNAL_ADDRESS=$2
                shift
                ;;
            --archive)
                [ "$#" -ge 2 ] || die '--archive 需要路径。'
                ARCHIVE_PATH=$2
                shift
                ;;
            --dir)
                [ "$#" -ge 2 ] || die '--dir 需要路径。'
                INSTALL_DIR=$2
                shift
                ;;
            --url)
                [ "$#" -ge 2 ] || die '--url 需要地址。'
                RELEASE_URL=$2
                shift
                ;;
            -h|--help|help)
                usage
                return 0
                ;;
            *)
                usage >&2
                die "未知参数: $1"
                ;;
        esac
        shift
    done

    require_user
    validate_external_address

    case "$COMMAND" in
        install|update)
            resolve_install_root 1
            install_server
            ;;
        start)
            resolve_install_root 0
            start_service
            ;;
        stop)
            resolve_install_root 0
            stop_service
            ;;
        restart)
            resolve_install_root 0
            restart_service
            ;;
        status)
            resolve_install_root 0
            status_service
            ;;
        health)
            resolve_install_root 0
            health_command
            ;;
        logs)
            resolve_install_root 0
            if [ -f "$LOG_FILE" ]; then
                tail -n 100 "$LOG_FILE"
            else
                say '暂无日志。'
            fi
            ;;
    esac
}

main "$@"
