#!/usr/bin/env bash
set -eu
umask 077

RELEASE_ASSET='astracraft2-server-linux-x86_64.tar.gz'
DEFAULT_URL="https://github.com/nekobyran/multiple-universe-server/releases/latest/download/$RELEASE_ASSET"

: "${HOME:?HOME is not set}"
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
Usage:
  $0 [install] [options]
  $0 start|stop|restart|status|health|logs

Installs and starts by default in the current user's directory. Root and systemd are not required.
Release asset:
  $DEFAULT_URL

Commands:
  install             Download or use a local archive, update and start (default)
  update              Alias for install
  start               Start the installed service
  stop                Stop the service
  restart             Restart the service
  status              Show process, configuration, and health status
  health              Check three game TCP ports and the lobby /health endpoint
  logs                Show recent logs

Options:
  --external-address HOST  Expose the game service by listening on 0.0.0.0 and
                           telling clients to connect to HOST. Only these two
                           configuration fields change. The admin panel is not started
  --archive PATH           Use a local release archive
  --dir PATH               Set the installation directory
  --url URL                Override the release download URL
  -h, --help               Show help

Environment variables:
  ASTRACRAFT_INSTALL_DIR       Installation directory
  ASTRACRAFT_SERVER_ARCHIVE    Local release archive
  ASTRACRAFT_SERVER_URL        Release download URL
  ASTRACRAFT_EXTERNAL_ADDRESS  Advertised game address during installation or update

Default installation directory: $INSTALL_DIR
By default, access is limited to 127.0.0.1. Updates preserve config.json, lobby.json, and the data directory.
EOF
}

die() {
    printf 'Error: %s\n' "$*" >&2
    exit 1
}

warn() {
    printf 'Notice: %s\n' "$*" >&2
}

say() {
    printf '%s\n' "$*"
}

cleanup_work() {
    [ -n "${WORK_DIR:-}" ] && [ -e "$WORK_DIR" ] || return 0
    case "$WORK_DIR" in
        "$TMP_ROOT"/astracraft2-install.*) rm -rf -- "$WORK_DIR" ;;
        *) warn "Unexpected temporary directory was not removed: $WORK_DIR" ;;
    esac
}
trap cleanup_work EXIT

require_user() {
    [ "$(id -u)" -ne 0 ] || die 'Run as a regular user, not with sudo or as root.'
    [ "$(uname -s)" = Linux ] || die 'This script supports Linux only.'
    case "$(uname -m)" in
        x86_64|amd64) ;;
        *) die "Only Linux x86_64 is supported; current architecture: $(uname -m)." ;;
    esac
}

resolve_install_root() {
    create=$1
    case "$INSTALL_DIR" in
        /*) ;;
        *) INSTALL_DIR="$PWD/$INSTALL_DIR" ;;
    esac
    if [ "$create" -eq 1 ]; then
        mkdir -p "$INSTALL_DIR" || die "Cannot create installation directory: $INSTALL_DIR"
    fi
    [ -d "$INSTALL_DIR" ] || die "Installation directory does not exist: $INSTALL_DIR"
    INSTALL_DIR=$(cd "$INSTALL_DIR" && pwd -P) || die "Cannot resolve installation directory: $INSTALL_DIR"
    [ "$INSTALL_DIR" != / ] || die 'The root directory cannot be used as the installation directory.'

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
        die 'Cannot verify the actual path of the installation subdirectory.'
    [ -f "$target/.astracraft-managed" ] || die 'Directory was not created by this installer; refusing to remove it.'
    [ -n "$target" ] || die 'Refusing to remove an empty path.'
    [ "$target" != "$INSTALL_DIR" ] || die 'Refusing to remove the entire installation directory.'
    case "$target" in
        "$INSTALL_DIR"/*) ;;
        *) die "Refusing to remove a path outside the installation directory: $target" ;;
    esac
    case "$target" in
        */../*|*/..) die "Refusing to remove a path containing ..: $target" ;;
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
    config_has_key "$key" "$file" || die "Configuration is missing field: $key"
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
        say 'The service is not running.'
        return 1
    fi
    if ! load_config "$CONFIG_FILE"; then
        say "Invalid configuration or health port is disabled: $CONFIG_FILE"
        return 1
    fi
    say "Process PID: $pid"
    for check in "auth:$AUTH_PORT" "login:$LOGIN_PORT" "game:$GAME_PORT" "lobby:$LOBBY_PORT"; do
        name=${check%%:*}
        port=${check#*:}
        if tcp_health "$HEALTH_HOST" "$port" 2; then
            say "TCP $name: OK ($HEALTH_HOST:$port)"
        else
            say "TCP $name: FAILED ($HEALTH_HOST:$port)"
            return 1
        fi
    done
    if http_health "$HEALTH_HOST" "$LOBBY_PORT"; then
        say 'HTTP /health: ready'
    else
        say 'HTTP /health: FAILED, service not ready'
        return 1
    fi
    return 0
}

ensure_runtime_dirs() {
    mkdir -p "$DATA_DIR" "$INSTALL_DIR/logs" "$INSTALL_DIR/run"
    chmod 700 "$DATA_DIR" "$INSTALL_DIR/logs" "$INSTALL_DIR/run"
}

start_service() {
    [ -f "$BINARY" ] || die "Server executable not found: $BINARY"
    [ -f "$CONFIG_FILE" ] || die "Configuration not found: $CONFIG_FILE"
    load_config "$CONFIG_FILE" || die "Configuration is missing required fields or lobby_port is disabled: $CONFIG_FILE"
    ensure_runtime_dirs

    if pid=$(running_pid); then
        say "Service is already running, PID $pid."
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
            say 'The service process exited.'
            tail -n 40 "$LOG_FILE" 2>/dev/null || true
            rm -f "$PID_FILE"
            return 1
        fi
        if health_quiet; then
            say "Service started, PID $pid."
            say "Advertised address: $ADVERTISED_IP"
            say "Game ports: $AUTH_PORT/$LOGIN_PORT/$GAME_PORT, lobby: $LOBBY_PORT"
            say "Configuration: $CONFIG_FILE"
            say "Database: $(resolve_config_path "$DB_PATH")"
            say "Log: $LOG_FILE"
            say 'Management panel: not started'
            return 0
        fi
        sleep 1
        waited=$((waited + 1))
    done

    say 'Port and /health checks did not pass within 30 seconds.'
    tail -n 40 "$LOG_FILE" 2>/dev/null || true
    return 1
}

stop_service() {
    if ! pid=$(running_pid); then
        rm -f "$PID_FILE"
        say 'Service is stopped.'
        return 0
    fi
    kill -TERM "$pid" 2>/dev/null || die "Cannot stop PID $pid."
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
    say "Service stopped, PID $pid."
}

restart_service() {
    stop_service
    start_service
}

status_service() {
    say "Installation directory: $INSTALL_DIR"
    say "Configuration file: $CONFIG_FILE"
    if pid=$(running_pid); then
        say "Process: running, PID $pid"
        if health_quiet; then
            say 'Health: ready'
            return 0
        fi
        say 'Health: unhealthy'
        return 1
    fi
    say 'Process: not running'
    return 3
}

ensure_work_dir() {
    if [ -z "$WORK_DIR" ]; then
        WORK_DIR=$(mktemp -d "$TMP_ROOT/astracraft2-install.XXXXXX") ||
            die 'Cannot create temporary directory.'
    fi
}

download_archive() {
    if [ -n "$ARCHIVE_PATH" ]; then
        case "$ARCHIVE_PATH" in
            /*) ARCHIVE_FILE=$ARCHIVE_PATH ;;
            *) ARCHIVE_FILE="$PWD/$ARCHIVE_PATH" ;;
        esac
        [ -f "$ARCHIVE_FILE" ] || die "Local archive does not exist: $ARCHIVE_FILE"
        return 0
    fi

    ensure_work_dir
    ARCHIVE_FILE="$WORK_DIR/$RELEASE_ASSET"
    say "Download: $RELEASE_URL"
    if command -v curl >/dev/null 2>&1; then
        curl --fail --location --retry 2 --output "$ARCHIVE_FILE" "$RELEASE_URL" ||
            die 'Release download failed.'
    elif command -v wget >/dev/null 2>&1; then
        wget -O "$ARCHIVE_FILE" "$RELEASE_URL" || die 'Release download failed.'
    else
        die 'curl or wget is required to download the release, or specify a local archive with ASTRACRAFT_SERVER_ARCHIVE.'
    fi
    [ -s "$ARCHIVE_FILE" ] || die 'Downloaded archive is empty.'
}

extract_archive() {
    ensure_work_dir
    STAGE_DIR="$WORK_DIR/package"
    mkdir "$STAGE_DIR"
    entries="$WORK_DIR/entries.txt"
    tar -tzf "$ARCHIVE_FILE" >"$entries" || die 'Cannot read the release archive.'
    while IFS= read -r raw_entry; do
        entry=${raw_entry#./}
        [ -n "$entry" ] || continue
        case "$entry" in
            /*) die "Archive contains an unsafe path: $raw_entry" ;;
        esac
        case "/$entry/" in
            */../*) die "Archive contains path traversal: $raw_entry" ;;
        esac
    done <"$entries"
    tar -xzf "$ARCHIVE_FILE" -C "$STAGE_DIR" --no-same-owner ||
        die 'Release extraction failed.'
    [ -f "$STAGE_DIR/server" ] || die 'Release archive root is missing server.'
    [ -f "$STAGE_DIR/config.json" ] || die 'Release archive root is missing config.json.'
    [ -f "$STAGE_DIR/lobby.json" ] || die 'Release archive root is missing lobby.json.'
    [ ! -L "$STAGE_DIR/server" ] || die 'Release server must not be a symbolic link.'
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
            say "Game service address changed to $EXTERNAL_ADDRESS; other configuration and user data were preserved."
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
                die 'The port range specified for initial installation is invalid.'
            for entry in auth_port:0 login_port:1 game_port:2 lobby_port:4; do
                key=${entry%:*}
                port=$((ASTRACRAFT_BASE_PORT + ${entry#*:}))
                sed -i -E "s/(\"$key\"[[:space:]]*:[[:space:]]*)[0-9]+/\1$port/" "$APP_NEXT/config.json"
            done
        fi
        chmod 600 "$APP_NEXT/config.json"
        say 'Initial installation configuration generated.'
    fi

    if [ -f "$LOBBY_FILE" ]; then
        cp -p "$LOBBY_FILE" "$APP_NEXT/lobby.json"
    fi
    chmod 600 "$APP_NEXT/config.json" "$APP_NEXT/lobby.json"

    if ! validate_app_tree "$APP_NEXT"; then
        safe_remove_under_install "$APP_NEXT"
        die 'Data files referenced by the release configuration are incomplete or lobby_port is invalid.'
    fi
}

install_server() {
    download_archive
    extract_archive
    prepare_app_next

    if [ -e "$APP_DIR" ] && { [ -L "$APP_DIR" ] || [ ! -f "$APP_DIR/.astracraft-managed" ]; }; then
        die 'Existing directory is not managed by this installer; refusing to replace it.'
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
        die 'The new version failed its startup checks.'
    fi
}

validate_external_address() {
    [ -z "$EXTERNAL_ADDRESS" ] && return 0
    case "$EXTERNAL_ADDRESS" in
        *[!A-Za-z0-9.-]*) die 'The external game address may contain only letters, numbers, dots, and hyphens.' ;;
    esac
}

main() {
    while [ "$#" -gt 0 ]; do
        case "$1" in
            install|update|start|stop|restart|status|health|logs)
                COMMAND=$1
                ;;
            --external-address)
                [ "$#" -ge 2 ] || die '--external-address requires an address.'
                EXTERNAL_ADDRESS=$2
                shift
                ;;
            --archive)
                [ "$#" -ge 2 ] || die '--archive requires a path.'
                ARCHIVE_PATH=$2
                shift
                ;;
            --dir)
                [ "$#" -ge 2 ] || die '--dir requires a path.'
                INSTALL_DIR=$2
                shift
                ;;
            --url)
                [ "$#" -ge 2 ] || die '--url requires a URL.'
                RELEASE_URL=$2
                shift
                ;;
            -h|--help|help)
                usage
                return 0
                ;;
            *)
                usage >&2
                die "Unknown argument: $1"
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
                say 'No logs available.'
            fi
            ;;
    esac
}

main "$@"
