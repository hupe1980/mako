#!/usr/bin/env bash
# `just doctor` — can this machine run `just dev`? One line per check, and for
# each miss the command that fixes it. `--quiet` prints only the misses and the
# warnings; the exit status is 1 when anything blocks `just dev`. `--gate`
# checks what `just ci` needs instead: a missing tool fails there only after the
# compile, an hour in.
#
# Bash 3.2 on purpose: it is the one macOS ships.
set -uo pipefail
cd "$(dirname "$0")/../.."

quiet=false gate=false
for arg in "$@"; do
  case "$arg" in
    --quiet) quiet=true ;;
    --gate) gate=true ;;
    *) echo "doctor: unknown option $arg (--quiet, --gate)" >&2; exit 2 ;;
  esac
done
goal='just dev'; $gate && goal='just ci'
green=$'\e[32m' red=$'\e[31m' yellow=$'\e[33m' dim=$'\e[2m' off=$'\e[0m'
missing=0

ok()   { $quiet || printf '  %s✓%s %s\n' "$green" "$off" "$1"; }
bad()  { printf '  %s✗%s %s\n      %s%s%s\n' "$red" "$off" "$1" "$dim" "$2" "$off"; missing=1; }
warn() { printf '  %s!%s %s\n      %s%s%s\n' "$yellow" "$off" "$1" "$dim" "$2" "$off"; }

# ── Docker and Compose v2 (the gate needs neither) ────────────────────────────
if $gate; then
  :
elif ! command -v docker >/dev/null 2>&1; then
  bad "Docker is missing" "install Docker Desktop (macOS) or Docker Engine: https://docs.docker.com/get-docker/"
elif ! docker info >/dev/null 2>&1; then
  bad "Docker is installed but not running" "open -a Docker   # macOS;   sudo systemctl start docker   # Linux"
else
  ok "Docker is running"
  if docker compose version >/dev/null 2>&1; then
    ok "Docker Compose v2 ($(docker compose version --short 2>/dev/null))"
  else
    bad "Docker Compose v2 is missing (\`docker compose\`, not \`docker-compose\`)" \
      "update Docker Desktop, or: sudo apt-get install docker-compose-plugin"
  fi
fi

# ── Rust: rustup and the pinned toolchain ─────────────────────────────────────
channel=$(sed -n 's/^channel *= *"\([^"]*\)".*/\1/p' rust-toolchain.toml)
if ! command -v rustup >/dev/null 2>&1; then
  bad "rustup is missing" "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
elif ! rustup toolchain list 2>/dev/null | grep -q "^$channel"; then
  bad "the pinned toolchain $channel is not installed (rust-toolchain.toml)" "rustup toolchain install $channel --component rustfmt,clippy"
else
  ok "Rust $channel (rust-toolchain.toml)"
fi

# ── The tools the scripts call ────────────────────────────────────────────────
for tool in curl perl python3; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    bad "$tool is missing" "brew install $tool   # macOS;   sudo apt-get install $tool   # Linux"
  fi
done

# ── What only the gate runs ───────────────────────────────────────────────────
if $gate; then
  for sub in deny machete hack; do
    if command -v "cargo-$sub" >/dev/null 2>&1; then
      ok "cargo-$sub"
    else
      bad "cargo-$sub is missing" "cargo install --locked cargo-$sub"
    fi
  done
  # makotest's virtual environment is built from this interpreter.
  want_python=$(sed -n 's/^requires-python *= *">=\([0-9.]*\)".*/\1/p' makotest/pyproject.toml)
  if command -v python3 >/dev/null 2>&1; then
    if python3 -c "import sys, venv; sys.exit(sys.version_info[:2] < tuple(map(int, '$want_python'.split('.'))))" 2>/dev/null; then
      ok "$(python3 --version)"
    else
      bad "$(python3 --version) lacks venv or is older than makotest's $want_python" "brew install python   # macOS;   sudo apt-get install python3-venv   # Linux"
    fi
  fi
  # The PDF guards read the mirror; without one they skip, and say so.
  want_poppler=$(tr -d '[:space:]' < xtask/pdftotext-version)
  have_poppler=$(pdftotext -v 2>&1 | sed -n 's/^pdftotext version //p')
  if [ "$have_poppler" = "$want_poppler" ]; then
    ok "Poppler $want_poppler"
  elif find regulatories -name '*.pdf' -print -quit 2>/dev/null | grep -q .; then
    bad "Poppler $want_poppler is required beside the PDF mirror${have_poppler:+, not $have_poppler} (xtask/pdftotext-version)" "brew install poppler   # macOS;   sudo apt-get install poppler-utils   # Linux"
  else
    warn "Poppler $want_poppler is missing — the quotation and profile checks skip" "brew install poppler   # macOS;   sudo apt-get install poppler-utils   # Linux"
  fi
fi

# ── Node, for the Desk (`just dev` runs without it, the gate does not) ────────
desk_miss() { if $gate; then bad "$1" "$2"; else warn "$1 — \`just dev\` runs without the Desk" "$2"; fi; }
want_node=$(cat desk/.node-version 2>/dev/null || echo 26)
if ! command -v node >/dev/null 2>&1; then
  desk_miss "Node is missing" "install Node $want_node (https://nodejs.org, or: fnm install $want_node)"
else
  have_node=$(node --version | sed 's/^v//; s/\..*//')
  if [ "$have_node" -lt "$want_node" ] 2>/dev/null; then
    desk_miss "Node $(node --version) is older than the Desk's $want_node" "fnm install $want_node, or nvm install $want_node"
  elif $gate; then
    ok "Node $(node --version) and npm $(npm --version 2>/dev/null)"
  elif [ ! -d desk/node_modules ]; then
    ok "Node $(node --version) and npm $(npm --version 2>/dev/null) — \`just dev\` installs the Desk's packages"
  else
    ok "Node $(node --version) and npm $(npm --version 2>/dev/null), the Desk's packages installed"
  fi
fi

# ── Ports: every service's (deploy/ports.toml), PostgreSQL's and the Desk's ───
if ! $gate; then
ports=$(sed -n '/^\[services\]/,/^\[/s/^[a-z][a-z-]* *= *\([0-9][0-9]*\).*/\1/p' deploy/ports.toml)
taken=""
for port in ${MAKO_DEV_PG_PORT:-5432} $ports 5173; do
  # A port `just dev`'s own PostgreSQL holds is ours.
  if docker ps --filter "publish=$port" --filter "label=com.docker.compose.project=mako-dev" -q 2>/dev/null | grep -q .; then
    continue
  fi
  if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
    holder=$(lsof -nP -iTCP:"$port" -sTCP:LISTEN -Fc 2>/dev/null | sed -n 's/^c//p' | head -1)
    bad "port $port is taken${holder:+ by $holder}" "stop it: lsof -nP -iTCP:$port -sTCP:LISTEN   (a running \`just dev\`? Ctrl-C it; \`just demo\`? just demo-down)"
    taken=yes
  fi
done
[ -z "$taken" ] && ok "ports ${MAKO_DEV_PG_PORT:-5432}, $(echo $ports | tr ' ' ',') and 5173 are free"
fi

# ── Disk: target/ grows to ~100 GB over a few rounds ──────────────────────────
free_kb=$(df -Pk . | awk 'NR==2 {print $4}')
free_gb=$((free_kb / 1024 / 1024))
if [ "$free_gb" -lt 20 ]; then
  bad "only ${free_gb} GB free — a build fails as \`No space left on device\`" "cargo clean   # target/ is rebuilt on the next build"
elif [ "$free_gb" -lt 100 ]; then
  warn "${free_gb} GB free — target/ grows to ~100 GB; a full disk fails a build as \`No space left on device\`" "cargo clean   # between long sessions, never while a build runs"
else
  ok "${free_gb} GB free"
fi

if [ "$missing" = 0 ]; then
  $quiet || printf '\n  %sready for `%s`%s\n' "$green" "$goal" "$off"
fi
exit "$missing"
