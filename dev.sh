#!/usr/bin/env bash
#
# PatientSpace dev startup script.
#
# Starts the Rust hub + Rust core + Svelte frontend, all in the background.
# Logs go to /tmp/patientspace-*.log
#
# Usage:
#   ./dev.sh          # start everything
#   ./dev.sh stop      # stop everything
#   ./dev.sh restart   # restart everything
#   ./dev.sh status     # check what's running
#   ./dev.sh seed       # seed 50 synthetic patients
#   ./dev.sh logs       # tail all logs

ROOT_DIR="$(cd "$(dirname "$0")" && pwd)"
PID_DIR="/tmp/patientspace-pids"
LOG_DIR="/tmp/patientspace-logs"
mkdir -p "$PID_DIR" "$LOG_DIR"

# Colors
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
NC='\033[0m'

info()  { echo -e "${GREEN}[INFO]${NC}  $*"; }
warn()  { echo -e "${YELLOW}[WARN]${NC}  $*"; }
error() { echo -e "${RED}[ERROR]${NC} $*"; }

# ---- Helpers ----

is_running() {
    local pidfile="$1"
    if [[ -f "$pidfile" ]]; then
        local pid
        pid=$(cat "$pidfile")
        if kill -0 "$pid" 2>/dev/null; then
            return 0
        fi
    fi
    return 1
}

start_process() {
    local name="$1"
    local pidfile="$PID_DIR/$name.pid"
    local logfile="$LOG_DIR/$name.log"
    shift 1

    if is_running "$pidfile"; then
        warn "$name is already running (PID $(cat "$pidfile"))"
        return 0
    fi

    info "Starting $name..."
    "$@" >"$logfile" 2>&1 &
    echo $! >"$pidfile"
    sleep 2

    if is_running "$pidfile"; then
        info "  $name started (PID $(cat "$pidfile"))"
    else
        error "  $name failed to start. Last 10 lines of log:"
        tail -10 "$logfile" 2>/dev/null || echo "    (no log file)"
        return 1
    fi
}

stop_process() {
    local name="$1"
    local pidfile="$PID_DIR/$name.pid"

    if is_running "$pidfile"; then
        local pid
        pid=$(cat "$pidfile")
        info "Stopping $name (PID $pid)..."
        kill "$pid" 2>/dev/null || true
        sleep 2
        kill -9 "$pid" 2>/dev/null || true
        rm -f "$pidfile"
        info "  $name stopped"
    else
        info "$name is not running"
        rm -f "$pidfile"
    fi
}

status_process() {
    local name="$1"
    local pidfile="$PID_DIR/$name.pid"

    if is_running "$pidfile"; then
        info "  $name: running (PID $(cat "$pidfile"))"
    else
        warn "  $name: not running"
    fi
}

# ---- Commands ----

cmd_start() {
    info "=== Starting PatientSpace dev environment ==="

    # Check for Rust
    if ! command -v cargo &>/dev/null; then
        if [[ -f "$HOME/.cargo/env" ]]; then
            info "Loading Rust environment..."
            source "$HOME/.cargo/env"
        else
            error "Rust is not installed. Install with: curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
            exit 1
        fi
    fi

    # Check for bun
    if ! command -v bun &>/dev/null; then
        error "Bun is not installed. Install from https://bun.sh"
        exit 1
    fi

    cd "$ROOT_DIR"

    # 1. Build Rust binaries
    info "Building Rust binaries (this may take a few minutes on first run)..."
    if ! cargo build -p patientspace-hub -p patientspace-core 2>&1; then
        error "Rust build failed. See errors above."
        exit 1
    fi
    info "  Rust build complete"

    # 2. Start hub
    PATIENTSPACE_HUB_BIND=0.0.0.0:8081 \
    PATIENTSPACE_HUB_DATABASE_URL="sqlite:${ROOT_DIR}/patientspace-hub.db?mode=rwc" \
    start_process "hub" \
        cargo run -p patientspace-hub
    if [[ $? -ne 0 ]]; then
        error "Failed to start hub. Aborting."
        exit 1
    fi

    # Wait for hub to be ready (cargo run may need to compile, give 60s)
    info "Waiting for hub to be ready..."
    local hub_ready=false
    for i in $(seq 1 60); do
        if curl -sf http://127.0.0.1:8081/health &>/dev/null; then
            info "  Hub is ready"
            hub_ready=true
            break
        fi
        sleep 1
    done
    if [[ "$hub_ready" != "true" ]]; then
        error "Hub did not become ready in 60s. Check $LOG_DIR/hub.log"
        tail -20 "$LOG_DIR/hub.log" 2>/dev/null
        exit 1
    fi

    # 3. Start core
    info "Starting core..."
    cd "$ROOT_DIR"
    PATIENTSPACE_FACILITY_ID=F-DEV1 \
    PATIENTSPACE_BIND=0.0.0.0:8080 \
    PATIENTSPACE_DATABASE_URL="sqlite:${ROOT_DIR}/patientspace-dev.db?mode=rwc" \
    PATIENTSPACE_HUB_URL=http://127.0.0.1:8081 \
    RUST_LOG=info \
    start_process "core" \
        cargo run -p patientspace-core
    if [[ $? -ne 0 ]]; then
        error "Failed to start core. Aborting."
        exit 1
    fi

    # Wait for core to be ready (cargo run may need to compile, give 60s)
    info "Waiting for core to be ready..."
    local core_ready=false
    for i in $(seq 1 60); do
        if curl -sf http://127.0.0.1:8080/health &>/dev/null; then
            info "  Core is ready"
            core_ready=true
            break
        fi
        sleep 1
    done
    if [[ "$core_ready" != "true" ]]; then
        error "Core did not become ready in 60s. Check $LOG_DIR/core.log"
        tail -20 "$LOG_DIR/core.log" 2>/dev/null
        exit 1
    fi

    # 4. Install frontend deps (if needed)
    if [[ ! -d "$ROOT_DIR/frontend/node_modules" ]]; then
        info "Installing frontend dependencies..."
        cd "$ROOT_DIR/frontend"
        if ! bun install; then
            error "Failed to install frontend dependencies."
            exit 1
        fi
        cd "$ROOT_DIR"
    fi

    # 5. Start frontend
    cd "$ROOT_DIR/frontend"
    start_process "frontend" \
        bun run dev -- --host 0.0.0.0
    cd "$ROOT_DIR"

    echo ""
    info "=== PatientSpace is running ==="
    echo ""
    echo "  Frontend:  http://localhost:5173"
    echo "  Core API:  http://localhost:8080/health"
    echo "  Hub:       http://localhost:8081/health"
    echo ""
    echo "  Logs:      $LOG_DIR/{hub,core,frontend}.log"
    echo "  Stop:      ./dev.sh stop"
    echo "  Seed data: ./dev.sh seed"
    echo ""
}

cmd_stop() {
    info "=== Stopping PatientSpace ==="
    stop_process "frontend"
    stop_process "core"
    stop_process "hub"
    info "All stopped."
}

cmd_restart() {
    cmd_stop
    echo ""
    cmd_start
}

cmd_status() {
    info "=== PatientSpace status ==="
    status_process "hub"
    status_process "core"
    status_process "frontend"
    echo ""

    if is_running "$PID_DIR/core.pid"; then
        local count
        count=$(curl -sf http://127.0.0.1:8080/health 2>/dev/null | grep -o '"envelope_count":[0-9]*' | grep -o '[0-9]*' || echo "?")
        info "Records in core: $count"
    fi

    if is_running "$PID_DIR/hub.pid"; then
        if curl -sf http://127.0.0.1:8081/health &>/dev/null; then
            info "Hub health: OK"
        else
            warn "Hub health: not responding"
        fi
    fi
}

cmd_seed() {
    info "=== Seeding 50 synthetic patients ==="
    if ! is_running "$PID_DIR/core.pid"; then
        error "Core is not running. Start with: ./dev.sh start"
        exit 1
    fi

    if command -v bun &>/dev/null; then
        bun run "$ROOT_DIR/scripts/seed.ts" --url http://localhost:8080
    else
        error "Bun is not installed. Install from https://bun.sh"
        exit 1
    fi
}

cmd_logs() {
    info "=== Tailing logs (Ctrl+C to exit) ==="
    echo ""
    tail -f "$LOG_DIR/hub.log" "$LOG_DIR/core.log" "$LOG_DIR/frontend.log" 2>/dev/null || {
        warn "No log files found. Start the services first: ./dev.sh start"
    }
}

cmd_reset() {
    info "=== Resetting PatientSpace databases ==="
    cmd_stop
    echo ""
    info "Deleting SQLite databases (all data will be lost)..."
    rm -f "$ROOT_DIR/patientspace-hub.db" "$ROOT_DIR/patientspace-hub.db-wal" "$ROOT_DIR/patientspace-hub.db-shm"
    rm -f "$ROOT_DIR/patientspace-dev.db" "$ROOT_DIR/patientspace-dev.db-wal" "$ROOT_DIR/patientspace-dev.db-shm"
    info "Databases deleted. Run './dev.sh start' to recreate from scratch."
    info "Then run './dev.sh seed' to load synthetic data."
}

# ---- Main ----

case "${1:-start}" in
    start)   cmd_start ;;
    stop)    cmd_stop ;;
    restart) cmd_restart ;;
    status)  cmd_status ;;
    seed)    cmd_seed ;;
    logs)    cmd_logs ;;
    reset)   cmd_reset ;;
    *)
        echo "Usage: ./dev.sh {start|stop|restart|status|seed|logs|reset}"
        echo ""
        echo "  start    Start hub + core + frontend (default)"
        echo "  stop     Stop all services"
        echo "  restart  Stop and start again"
        echo "  status   Show running status"
        echo "  seed     Seed 50 synthetic patients via the API"
        echo "  logs     Tail all log files"
        echo "  reset    Delete databases and start fresh (use when migrations change)"
        exit 1
        ;;
esac
