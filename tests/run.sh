#!/usr/bin/env bash
set -euo pipefail

# =============================================================================
# run.sh — Run functional tests against database containers
#
# Each service in compose.yml uses random port assignment and seeds via
# /docker-entrypoint-initdb.d/ volume mounts.
#
# Usage:
#   ./tests/run.sh                                         # Newest version per backend
#   ./tests/run.sh --all-versions                          # Every Supported version
#   ./tests/run.sh --filter mariadb                        # Newest MariaDB
#   ./tests/run.sh --all-versions --filter mariadb         # Every MariaDB version
#   ./tests/run.sh --all-versions --filter mariadb_10_11   # One specific service
#   ./tests/run.sh --jobs 1                                # One entry at a time
#   ./tests/run.sh --help                                  # Show usage
#
# Environment:
#   TIMEOUT=30      Container readiness timeout in seconds (default: 30)
#   TESTS_JOBS=3    Matrix entries run at once (default: 3)
#   TESTS_PROJECT   Compose project name (default: dbmcp-tests-<checkout hash>)
# =============================================================================

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
COMPOSE_FILE="$SCRIPT_DIR/compose.yml"

# One Compose project per checkout, so runs from different worktrees get their
# own containers, network, and cleanup. TESTS_PROJECT overrides it; an inherited
# COMPOSE_PROJECT_NAME is ignored, since cleanup runs `down -v` on the project.
COMPOSE_PROJECT_NAME="${TESTS_PROJECT:-dbmcp-tests-$(printf '%s' "$SCRIPT_DIR" | sha256sum | cut -c1-8)}"
export COMPOSE_PROJECT_NAME
TIMEOUT="${TIMEOUT:-30}"
TEST_TYPE="${TEST_TYPE:-all}"
JOBS="${TESTS_JOBS:-3}"

# Matrix: service_name:db_type:container_port:newest
#   service_name    — matches compose.yml service; its prefix before `_` is the
#                     DBMCP_DB_BACKEND passed to the functional tests
#   db_type         — mysql, postgres, sqlite, or telemetry
#   container_port  — internal port to resolve via `docker compose port`
#   newest          — `newest` marks the default-run entry per backend
#
# The versions are edited by hand together with compose.yml and ci.yml.
#
# Test binary names are derived by convention:
#   functional → functional_$type (e.g. "functional_mysql", "functional_sqlite")
#   approval   → approval_$type   (e.g. "approval_mysql", "approval_sqlite")
#   ssh        → functional_ssh for mysql/postgres, run through the sshd service
#   policy     → policy_$type for mysql/postgres: the backend crate's ignored
#                lib tests, which call private policy functions on the database
#                (ssh and policy also run dbmcp-app's ignored late-opening test)
#   telemetry  → functional_telemetry against the HTTPS collector (functional only)
MATRIX=(
    "mariadb_10_11:mysql:3306:"
    "mariadb_11_4:mysql:3306:"
    "mariadb_11_8:mysql:3306:"
    "mariadb_12_3:mysql:3306:"
    "mariadb_13_0:mysql:3306:newest"
    "mysql_8_4:mysql:3306:"
    "mysql_9_7:mysql:3306:"
    "mysql_26_10:mysql:3306:newest"
    "postgres_15:postgres:5432:"
    "postgres_16:postgres:5432:"
    "postgres_17:postgres:5432:"
    "postgres_18:postgres:5432:"
    "postgres_19:postgres:5432:newest"
    "sqlite:sqlite:0:newest"
    "telemetry:telemetry:4318:newest"
)

declare -a RESULTS=()
OVERALL_EXIT=0

# Parallel runs only: the entries' logs, results, temp files, and locks.
ENTRY_DIR=""

cleanup() {
    # Parallel entries run in their own process groups.
    local pid
    for pid in $(jobs -p); do
        kill -- "-$pid" 2>/dev/null || true
    done
    wait 2>/dev/null || true
    [ -n "$ENTRY_DIR" ] && rm -rf "$ENTRY_DIR"
    remove_telemetry_tls
    echo ""
    echo "Cleaning up containers..."
    docker compose -f "$COMPOSE_FILE" down -v --remove-orphans 2>/dev/null || true
}
# Signals exit, so the EXIT trap cleans up once and the run stops.
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------

usage() {
    cat <<'EOF'
Usage: ./tests/run.sh [OPTIONS]

Run functional tests against database containers.


Options:
  --all-versions       Run every Supported version, not just the newest
  --filter <pattern>   Run only services matching pattern (substring match)
  --type <type>        Test type: functional, approval, or all (default: all)
  --jobs <n>           Matrix entries run at once (default: 3)
  --help               Show this help message

Examples:
  ./tests/run.sh                                         # Newest version per backend
  ./tests/run.sh --all-versions                          # Every Supported version
  ./tests/run.sh --filter postgres                       # Newest PostgreSQL only
  ./tests/run.sh --all-versions --filter postgres        # Every PostgreSQL version
  ./tests/run.sh --all-versions --filter mariadb_10_11   # One specific service
  ./tests/run.sh --filter sqlite                         # SQLite only
  ./tests/run.sh --filter telemetry                      # HTTPS telemetry collector only
  ./tests/run.sh --type functional                       # Functional tests only
  ./tests/run.sh --type approval                         # Approval/snapshot tests only
  ./tests/run.sh --jobs 1                                # One entry at a time

Environment:
  TIMEOUT=30      Container readiness timeout in seconds (default: 30)
  TESTS_JOBS=3    Matrix entries run at once (default: 3)
  TESTS_PROJECT   Compose project name (default: dbmcp-tests-<checkout hash>)
EOF
}

check_docker() {
    if ! command -v docker &>/dev/null; then
        echo "ERROR: Docker is not installed or not in PATH."
        echo "Install Docker: https://docs.docker.com/get-docker/"
        exit 2
    fi
    if ! docker info &>/dev/null; then
        echo "ERROR: Docker daemon is not running."
        echo "Start Docker and try again."
        exit 2
    fi
}

check_nextest() {
    if ! cargo nextest --version &>/dev/null; then
        echo "ERROR: cargo-nextest is not installed."
        echo "Install it: https://nexte.st/docs/installation/pre-built-binaries/"
        exit 2
    fi
}

wait_for_ready() {
    local service="$1"
    local db_type="$2"
    local elapsed=0

    echo -n "  Waiting for readiness..."
    while [ $elapsed -lt "$TIMEOUT" ]; do
        case "$db_type" in
            mysql)
                if docker compose -f "$COMPOSE_FILE" exec -T "$service" \
                    mariadb -h 127.0.0.1 --protocol=TCP -u root app -e "SELECT 1 FROM post_tags LIMIT 1" &>/dev/null 2>&1 \
                || docker compose -f "$COMPOSE_FILE" exec -T "$service" \
                    mysql -h 127.0.0.1 --protocol=TCP -u root app -e "SELECT 1 FROM post_tags LIMIT 1" &>/dev/null 2>&1; then
                    echo " OK (${elapsed}s)"
                    return 0
                fi
                ;;
            postgres)
                if docker compose -f "$COMPOSE_FILE" exec -T "$service" \
                    pg_isready -h 127.0.0.1 -p 5432 -U postgres &>/dev/null 2>&1; then
                    echo " OK (${elapsed}s)"
                    return 0
                fi
                ;;
            telemetry)
                # The image has no shell for a healthcheck; probe TLS from the host.
                if curl -s -o /dev/null --cacert "$TELEMETRY_TLS/ca.pem" "$TELEMETRY_ENDPOINT/v1/metrics"; then
                    echo " OK (${elapsed}s)"
                    return 0
                fi
                ;;
        esac
        sleep 1
        elapsed=$((elapsed + 1))
    done

    echo " TIMEOUT after ${TIMEOUT}s"
    return 1
}

# Starts the sshd service once and waits for its healthcheck; a failed start is not retried.
SSHD_PORT=""
ensure_sshd() {
    [ "$SSHD_PORT" = failed ] && return 1
    [ -n "$SSHD_PORT" ] && return 0

    echo -n "  Starting sshd..."
    if ! docker compose -f "$COMPOSE_FILE" up -d --wait sshd 2>/dev/null; then
        echo " FAILED"
        docker compose -f "$COMPOSE_FILE" logs sshd 2>/dev/null | tail -20
        SSHD_PORT=failed
        return 1
    fi
    SSHD_PORT=$(docker compose -f "$COMPOSE_FILE" port sshd 2222 2>/dev/null | cut -d: -f2)
    echo " OK"
}

# Throwaway CA + 127.0.0.1 cert; world-readable for the non-root collector.
TELEMETRY_TLS=""
TELEMETRY_ENDPOINT=""
make_telemetry_tls() {
    TELEMETRY_TLS=$(mktemp -d ${ENTRY_DIR:+-p "$ENTRY_DIR"}) || return 1
    local dir="$TELEMETRY_TLS"
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 1 -subj "/CN=dbmcp test CA" \
        -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign" \
        -keyout "$dir/ca.key" -out "$dir/ca.pem" >/dev/null 2>&1 || return 1
    openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -subj "/CN=127.0.0.1" \
        -keyout "$dir/server.key" -out "$dir/server.csr" >/dev/null 2>&1 || return 1
    openssl x509 -req -in "$dir/server.csr" -CA "$dir/ca.pem" -CAkey "$dir/ca.key" -CAcreateserial \
        -days 1 -out "$dir/server.pem" \
        -extfile <(printf 'subjectAltName=IP:127.0.0.1\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n') \
        >/dev/null 2>&1 || return 1
    chmod 755 "$dir"
    chmod 644 "$dir"/*
}

remove_telemetry_tls() {
    [ -n "$TELEMETRY_TLS" ] && rm -rf "$TELEMETRY_TLS"
    TELEMETRY_TLS=""
}

# Records `service` as skipped after `start_time` and fails the run.
skip_telemetry() {
    RESULTS+=("$1|SKIP|0|$(( $(date +%s) - $2 ))")
    OVERALL_EXIT=1
}

run_telemetry() {
    local service="$1"
    local container_port="$2"
    local start_time
    start_time=$(date +%s)

    echo ""
    echo "=== Testing ${service} (${TEST_TYPE}) ==="
    if [ "$TEST_TYPE" = "approval" ]; then
        echo "  No approval tests; skipped."
        RESULTS+=("${service}|SKIP|0|0")
        return
    fi
    if ! command -v openssl &>/dev/null || ! command -v curl &>/dev/null; then
        echo "  openssl and curl are required"
        skip_telemetry "$service" "$start_time"; return
    fi

    if ! make_telemetry_tls; then
        echo "  Generating the test CA with openssl failed"
        skip_telemetry "$service" "$start_time"; return
    fi
    echo -n "  Starting collector..."
    if ! TELEMETRY_TLS_DIR="$TELEMETRY_TLS" docker compose -f "$COMPOSE_FILE" up -d "$service" 2>/dev/null; then
        echo " FAILED"
        skip_telemetry "$service" "$start_time"; return
    fi
    local host_port
    host_port=$(docker compose -f "$COMPOSE_FILE" port "$service" "$container_port" 2>/dev/null | cut -d: -f2)
    TELEMETRY_ENDPOINT="https://127.0.0.1:${host_port}"

    echo " OK"
    if ! wait_for_ready "$service" telemetry; then
        docker compose -f "$COMPOSE_FILE" logs "$service" 2>/dev/null | tail -20
        docker compose -f "$COMPOSE_FILE" rm -s -f -v "$service" >/dev/null 2>&1 || true
        skip_telemetry "$service" "$start_time"; return
    fi

    echo "  Running cargo nextest..."
    local test_exit=0
    local test_output
    # The export goes to loopback; a developer's proxy must not carry it.
    test_output=$(
        env -u ALL_PROXY -u all_proxy -u HTTPS_PROXY -u https_proxy -u HTTP_PROXY -u http_proxy \
        TELEMETRY_ENDPOINT="$TELEMETRY_ENDPOINT" TELEMETRY_CA="$TELEMETRY_TLS/ca.pem" \
        TELEMETRY_COLLECTOR="$(docker compose -f "$COMPOSE_FILE" ps -q "$service")" \
        cargo nextest run --workspace --no-fail-fast --ignore-default-filter -E "binary_id(dbmcp::functional_telemetry)" 2>&1
    ) || test_exit=$?
    echo "$test_output" | grep -E "^ *(PASS|FAIL|SIG[A-Z]+|ABORT|TIMEOUT|LEAK|Summary) " || true
    local test_count
    test_count=$(echo "$test_output" | grep -oP '^ *Summary .* \K\d+(?= passed)' | tail -n 1 || true)

    echo -n "  Stopping collector..."
    docker compose -f "$COMPOSE_FILE" rm -s -f -v "$service" >/dev/null 2>&1 || true
    remove_telemetry_tls
    echo " OK"

    local duration=$(( $(date +%s) - start_time ))
    if [ "$test_exit" -eq 0 ]; then
        RESULTS+=("${service}|PASS|${test_count:-0}|${duration}")
    else
        RESULTS+=("${service}|FAIL|${test_count:-0}|${duration}")
        OVERALL_EXIT=1
        echo "$test_output" | tail -40
        echo "  FAILED — see output above"
    fi
}

# Returns space-separated list of test binaries for a given db_type
test_bins_for() {
    local db_type="$1"
    local bins=""
    if [ "$TEST_TYPE" = "all" ] || [ "$TEST_TYPE" = "functional" ]; then
        bins="functional_${db_type}"
        if [ "$db_type" != "sqlite" ]; then
            bins="$bins functional_ssh policy_${db_type}"
        fi
    fi
    if [ "$TEST_TYPE" = "all" ] || [ "$TEST_TYPE" = "approval" ]; then
        bins="${bins:+$bins }approval_${db_type}"
    fi
    echo "$bins"
}

# ---------------------------------------------------------------------------
# Run one matrix entry
# ---------------------------------------------------------------------------

run_entry() {
    local service="$1"
    local db_type="$2"
    local container_port="$3"
    local backend="${service%%_*}"

    local test_bins
    test_bins=$(test_bins_for "$db_type")

    echo ""
    echo "=== Testing ${service} (${TEST_TYPE}) ==="
    local start_time
    start_time=$(date +%s)

    local test_exit=0
    local test_output
    local test_count=0

    if [ "$db_type" = "sqlite" ]; then
        local db_path="${SCRIPT_DIR}/database.db"

        echo -n "  Generating database via Docker Compose..."
        if ! DOCKER_UID="$(id -u)" DOCKER_GID="$(id -g)" \
            docker compose -f "$COMPOSE_FILE" run --rm sqlite 2>/dev/null; then
            echo " FAILED"
            RESULTS+=("${service}|SKIP|0|$(( $(date +%s) - start_time ))")
            OVERALL_EXIT=1; return
        fi
        echo " OK"

        echo "  Running cargo nextest..."
        for bin in $test_bins; do
            test_output=$(
                DB_PATH="$db_path" \
                cargo nextest run --workspace --no-fail-fast --ignore-default-filter -E "binary_id(dbmcp::$bin)" 2>&1
            ) || test_exit=$?
            echo "$test_output" | grep -E "^ *(PASS|FAIL|SIG[A-Z]+|ABORT|TIMEOUT|LEAK|Summary) " || true
            local count
            count=$(echo "$test_output" | grep -oP '^ *Summary .* \K\d+(?= passed)' | tail -n 1 || true)
            test_count=$((test_count + ${count:-0}))
        done

        rm -f "$db_path"
    else
        echo -n "  Starting container..."
        if ! docker compose -f "$COMPOSE_FILE" up -d "$service" 2>/dev/null; then
            echo " FAILED"
            RESULTS+=("${service}|SKIP|0|$(( $(date +%s) - start_time ))")
            OVERALL_EXIT=1; return
        fi
        echo " OK"

        local host_port
        host_port=$(docker compose -f "$COMPOSE_FILE" port "$service" "$container_port" 2>/dev/null | cut -d: -f2)

        if ! wait_for_ready "$service" "$db_type"; then
            echo "  Container failed to become healthy. Logs:"
            docker compose -f "$COMPOSE_FILE" logs "$service" 2>/dev/null | tail -20
            docker compose -f "$COMPOSE_FILE" stop "$service" 2>/dev/null || true
            docker compose -f "$COMPOSE_FILE" rm -f -v "$service" 2>/dev/null || true
            RESULTS+=("${service}|SKIP|0|$(( $(date +%s) - start_time ))")
            OVERALL_EXIT=1; return
        fi

        echo "  Running cargo nextest..."
        for bin in $test_bins; do
            # Parallel entries take turns on suites with shared state: one sshd,
            # which the SSH suite restarts, and each approval binary's snapshots.
            local serial=()
            if [ -n "$ENTRY_DIR" ] && [[ "$bin" == functional_ssh || "$bin" == approval_* ]]; then
                serial=(flock "$ENTRY_DIR/$bin.lock")
            fi
            if [ "$bin" = "functional_ssh" ]; then
                if ! ensure_sshd; then
                    test_exit=1
                    continue
                fi
                # MySQL generates a CA on first boot; its TLS tests skip without one.
                local tls_ca
                local tls_env=()
                tls_ca=$(mktemp ${ENTRY_DIR:+-p "$ENTRY_DIR"})
                if docker compose -f "$COMPOSE_FILE" exec -T "$service" \
                    cat /var/lib/mysql/ca.pem > "$tls_ca" 2>/dev/null && [ -s "$tls_ca" ]; then
                    tls_env=("TLS_TEST_CA=$tls_ca")
                fi
                # DBMCP_DB_HOST is the compose service name: only sshd can resolve it.
                test_output=$(
                    env DBMCP_DB_BACKEND="$db_type" DBMCP_DB_HOST="$service" DBMCP_DB_PORT="$container_port" \
                    DBMCP_SSH_HOST=127.0.0.1 DBMCP_SSH_PORT="$SSHD_PORT" \
                    DBMCP_SSH_USER=dbmcp DBMCP_SSH_PASSWORD=dbmcp \
                    DBMCP_SSH_STRICT_HOST_KEY_CHECKING=no \
                    SSHD_CONTAINER="$(docker compose -f "$COMPOSE_FILE" ps -q sshd)" \
                    ${tls_env[@]+"${tls_env[@]}"} \
                    ${serial[@]+"${serial[@]}"} \
                    cargo nextest run --workspace --no-fail-fast --ignore-default-filter --run-ignored all \
                        -E "binary_id(dbmcp::$bin) | (package(dbmcp-app) & kind(lib) & test(/^late::tests::a_real_database/))" 2>&1
                ) || test_exit=$?
                rm -f "$tls_ca"
            elif [ "$bin" = "policy_${db_type}" ]; then
                test_output=$(
                    DBMCP_DB_BACKEND="$backend" DBMCP_DB_HOST=127.0.0.1 DBMCP_DB_PORT="$host_port" \
                    cargo nextest run --workspace --no-fail-fast -E "(package(dbmcp-${db_type}) | package(dbmcp-app)) & kind(lib)" --run-ignored only 2>&1
                ) || test_exit=$?
            else
                test_output=$(
                    DBMCP_DB_BACKEND="$backend" DBMCP_DB_HOST=127.0.0.1 DBMCP_DB_PORT="$host_port" \
                    ${serial[@]+"${serial[@]}"} \
                    cargo nextest run --workspace --no-fail-fast --ignore-default-filter -E "binary_id(dbmcp::$bin)" 2>&1
                ) || test_exit=$?
            fi
            echo "$test_output" | grep -E "^ *(PASS|FAIL|SIG[A-Z]+|ABORT|TIMEOUT|LEAK|Summary) " || true
            local count
            count=$(echo "$test_output" | grep -oP '^ *Summary .* \K\d+(?= passed)' | tail -n 1 || true)
            test_count=$((test_count + ${count:-0}))
        done

        echo -n "  Stopping container..."
        docker compose -f "$COMPOSE_FILE" stop "$service" 2>/dev/null || true
        docker compose -f "$COMPOSE_FILE" rm -f -v "$service" 2>/dev/null || true
        echo " OK"
    fi

    local duration=$(( $(date +%s) - start_time ))
    if [ "$test_exit" -eq 0 ]; then
        RESULTS+=("${service}|PASS|${test_count}|${duration}")
    else
        RESULTS+=("${service}|FAIL|${test_count}|${duration}")
        OVERALL_EXIT=1
        echo "  FAILED — see output above"
    fi
}

# Runs one `service:db_type:container_port:newest` matrix entry.
run_one() {
    local service db_type container_port
    IFS=':' read -r service db_type container_port _ <<< "$1"
    if [ "$db_type" = "telemetry" ]; then
        run_telemetry "$service" "$container_port"
    else
        run_entry "$service" "$db_type" "$container_port"
    fi
}

# ---------------------------------------------------------------------------
# Parallel runs
# ---------------------------------------------------------------------------

# Prints finished entries in matrix order and merges their results.
NEXT_ENTRY=0
flush_entries() {
    while [ "$NEXT_ENTRY" -lt "${#SELECTED[@]}" ] && [ -f "$ENTRY_DIR/$NEXT_ENTRY.exit" ]; do
        cat "$ENTRY_DIR/$NEXT_ENTRY.log"
        if [ -f "$ENTRY_DIR/$NEXT_ENTRY.result" ]; then
            mapfile -t -O "${#RESULTS[@]}" RESULTS < "$ENTRY_DIR/$NEXT_ENTRY.result"
        else
            # The entry stopped before recording a result.
            RESULTS+=("${SELECTED[$NEXT_ENTRY]%%:*}|FAIL|0|0")
        fi
        if [ "$(< "$ENTRY_DIR/$NEXT_ENTRY.exit")" -ne 0 ]; then
            OVERALL_EXIT=1
        fi
        NEXT_ENTRY=$((NEXT_ENTRY + 1))
    done
}

# Records entry `$2`'s exit code `$1`; the rename makes the file appear whole.
finish_entry() {
    echo "$1" > "$ENTRY_DIR/$2.exit.tmp"
    mv "$ENTRY_DIR/$2.exit.tmp" "$ENTRY_DIR/$2.exit"
}

# Runs the selected entries, at most JOBS at once, each in its own subshell
# and process group, with its output buffered to a log file.
run_parallel() {
    ENTRY_DIR=$(mktemp -d)

    # Creates the project network and sshd before the entries race for them.
    docker compose -f "$COMPOSE_FILE" up --no-start sshd >/dev/null 2>&1 || true
    local entry db_type
    for entry in "${SELECTED[@]}"; do
        IFS=':' read -r _ db_type _ _ <<< "$entry"
        if [[ " $(test_bins_for "$db_type") " == *" functional_ssh "* ]]; then
            ensure_sshd || true
            break
        fi
    done

    set -m
    local i=0
    for entry in "${SELECTED[@]}"; do
        while [ "$(jobs -rp | wc -l)" -ge "$JOBS" ]; do
            wait -n 2>/dev/null || true
            flush_entries
        done
        echo "Started ${entry%%:*}"
        # Under `set -m` a background job keeps the terminal as stdin; a read
        # from it would stop the job.
        (
            trap 'finish_entry "$?" "$i"' EXIT
            # Drops the results the subshell copied from the parent.
            RESULTS=()
            OVERALL_EXIT=0
            run_one "$entry"
            if [ ${#RESULTS[@]} -gt 0 ]; then
                printf '%s\n' "${RESULTS[@]}" > "$ENTRY_DIR/$i.result"
            fi
            exit "$OVERALL_EXIT"
        ) < /dev/null > "$ENTRY_DIR/$i.log" 2>&1 &
        i=$((i + 1))
    done
    while [ -n "$(jobs -rp)" ]; do
        wait -n 2>/dev/null || true
        flush_entries
    done
    set +m
}

# ---------------------------------------------------------------------------
# Summary
# ---------------------------------------------------------------------------

print_summary() {
    echo ""
    echo "╔══════════════════╦════════╦═══════╦══════════╗"
    echo "║ Service          ║ Status ║ Tests ║ Duration ║"
    echo "╠══════════════════╬════════╬═══════╬══════════╣"

    local total_tests=0 fail_count=0 entry_count=0

    for result in "${RESULTS[@]}"; do
        IFS='|' read -r svc status tests duration <<< "$result"
        printf "║ %-16s ║ %-6s ║ %-5s ║ %6ss ║\n" "$svc" "$status" "$tests" "$duration"
        total_tests=$((total_tests + tests))
        entry_count=$((entry_count + 1))
        [ "$status" != "PASS" ] && fail_count=$((fail_count + 1))
    done

    echo "╠══════════════════╬════════╬═══════╬══════════╣"

    local overall="PASS"
    [ "$fail_count" -gt 0 ] && overall="${fail_count} FAIL"
    # Wall-clock time: parallel entries overlap.
    local total_duration=$(( $(date +%s) - RUN_START ))
    local dfmt="${total_duration}s"
    [ "$total_duration" -ge 60 ] && dfmt="$((total_duration / 60))m $((total_duration % 60))s"

    printf "║ %-16s ║ %-6s ║ %-5s ║ %6s  ║\n" "TOTAL ($entry_count)" "$overall" "$total_tests" "$dfmt"
    echo "╚══════════════════╩════════╩═══════╩══════════╝"
}

# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------

FILTER=""
ALL_VERSIONS=false
while [[ $# -gt 0 ]]; do
    case "$1" in
        --all-versions) ALL_VERSIONS=true; shift ;;
        --filter) FILTER="$2"; shift 2 ;;
        --type) TEST_TYPE="$2"; shift 2 ;;
        --jobs) JOBS="$2"; shift 2 ;;
        --help|-h) usage; exit 0 ;;
        *) echo "Unknown option: $1"; usage; exit 1 ;;
    esac
done

case "$TEST_TYPE" in
    functional|approval|all) ;;
    *) echo "ERROR: --type must be one of: functional, approval, all"; exit 1 ;;
esac

if ! [[ "$JOBS" =~ ^[1-9][0-9]*$ ]]; then
    echo "ERROR: --jobs must be a positive integer"; exit 1
fi
# Parallel runs need `wait -n` (bash 4.3) and flock (util-linux).
if [ "$JOBS" -gt 1 ] && { ! command -v flock &>/dev/null \
    || (( BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] < 403 )); }; then
    echo "NOTE: parallel runs need bash >= 4.3 and flock; running one entry at a time."
    JOBS=1
fi

check_docker
check_nextest

VERSIONS="newest"
[ "$ALL_VERSIONS" = true ] && VERSIONS="all"
echo "Database Functional Test Suite (type: ${TEST_TYPE}, versions: ${VERSIONS}, jobs: ${JOBS})"
echo "=============================================="
echo "Building project..."
cargo nextest run --workspace --no-run 2>/dev/null || { echo "ERROR: Failed to build test binaries"; exit 2; }

SELECTED=()
for entry in "${MATRIX[@]}"; do
    IFS=':' read -r service _ _ newest <<< "$entry"
    [ "$ALL_VERSIONS" = false ] && [ "$newest" != "newest" ] && continue
    [ -n "$FILTER" ] && [[ "$service" != *"$FILTER"* ]] && continue
    SELECTED+=("$entry")
done

# Pull every selected image at once; compose pulls in parallel.
PULL=()
for entry in "${SELECTED[@]}"; do
    service="${entry%%:*}"
    [ "$service" != sqlite ] && PULL+=("$service")
done
[ ${#PULL[@]} -gt 0 ] && docker compose -f "$COMPOSE_FILE" pull -q "${PULL[@]}" sshd >/dev/null 2>&1 || true

RUN_START=$(date +%s)
if [ "$JOBS" -gt 1 ] && [ ${#SELECTED[@]} -gt 1 ]; then
    run_parallel
else
    for entry in "${SELECTED[@]}"; do
        run_one "$entry"
    done
fi

if [ ${#RESULTS[@]} -eq 0 ]; then
    echo "No matrix entries matched filter: $FILTER"
    [ "$ALL_VERSIONS" = false ] && echo "Only the newest version per backend runs by default; add --all-versions to match older ones."
    exit 1
fi

print_summary
exit $OVERALL_EXIT
