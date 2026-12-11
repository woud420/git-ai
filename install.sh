#!/bin/bash

set -euo pipefail
IFS=$'\n\t'

# ============================================================
# Ensure HOME is set when running via MDMs (e.g. JAMF) or other environments where HOME may be unbound.
# ============================================================
INSTALL_USER=""

if [ -z "${HOME:-}" ]; then
    if command -v scutil >/dev/null 2>&1; then
        CURRENT_USER=$( /usr/sbin/scutil <<< "show State:/Users/ConsoleUser" | awk '/Name :/ { print $3 }' || true )
        if [ -n "${CURRENT_USER:-}" ] && [ "$CURRENT_USER" != "loginwindow" ] && [ "$CURRENT_USER" != "_mbsetupuser" ]; then
            export HOME=$( /usr/bin/dscl . -read "/Users/$CURRENT_USER" NFSHomeDirectory | awk '{print $2}' )
            INSTALL_USER="$CURRENT_USER"
        else
            echo "Error: No console user logged in. Deferring installation." >&2
            exit 1
        fi
    elif id -un >/dev/null 2>&1; then
        INSTALL_USER="$(id -un)"
        export HOME=$(getent passwd "$INSTALL_USER" | cut -d: -f6)
        if [ -z "$HOME" ]; then
            export HOME="/root"
        fi
    else
        export HOME="/root"
    fi
fi

# Ensure SHELL is set (also may be unbound in JAMF)
if [ -z "${SHELL:-}" ]; then
    if command -v zsh >/dev/null 2>&1; then
        SHELL="$(command -v zsh)"
    elif command -v bash >/dev/null 2>&1; then
        SHELL="$(command -v bash)"
    else
        SHELL="/bin/sh"
    fi
    export SHELL
fi

# Colors for output
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[0;33m'
NC='\033[0m' # No Color

# GitHub repository details
# Replaced during release builds with the actual repository (e.g., "git-ai-project/git-ai")
# When set to __REPO_PLACEHOLDER__, defaults to "git-ai-project/git-ai"
REPO="__REPO_PLACEHOLDER__"
if [ "$REPO" = "__REPO_PLACEHOLDER__" ]; then
    REPO="git-ai-project/git-ai"
fi

# Version placeholder - replaced during release builds with actual version (e.g., "v1.0.24")
# When set to __VERSION_PLACEHOLDER__, defaults to "latest"
PINNED_VERSION="__VERSION_PLACEHOLDER__"

# Embedded checksums - replaced during release builds with actual SHA256 checksums
# Format: "hash  filename|hash  filename|..." (pipe-separated)
# When set to __CHECKSUMS_PLACEHOLDER__, checksum verification is skipped
EMBEDDED_CHECKSUMS="__CHECKSUMS_PLACEHOLDER__"

# Function to print error messages
error() {
    echo -e "${RED}Error: $1${NC}" >&2
    exit 1
}

warn() {
    echo -e "${YELLOW}Warning: $1${NC}" >&2
}

# Function to print success messages
success() {
    echo -e "${GREEN}$1${NC}"
}

# Function to verify checksum of downloaded binary
verify_checksum() {
    local file="$1"
    local binary_name="$2"

    # Skip verification if no checksums are embedded
    if [ "$EMBEDDED_CHECKSUMS" = "__CHECKSUMS_PLACEHOLDER__" ]; then
        return 0
    fi

    # Extract expected checksum for this binary
    local expected=""
    local old_ifs="$IFS"
    IFS='|' read -ra CHECKSUM_ENTRIES <<< "$EMBEDDED_CHECKSUMS"
    IFS="$old_ifs"
    for entry in "${CHECKSUM_ENTRIES[@]}"; do
        if [[ "$entry" =~ ^[[:xdigit:]]+[[:space:]]+$binary_name$ ]]; then
            expected=$(echo "$entry" | awk '{print $1}')
            break
        fi
    done

    if [ -z "$expected" ]; then
        error "No checksum found for $binary_name"
    fi

    # Calculate actual checksum
    local actual=""
    if command -v sha256sum >/dev/null 2>&1; then
        actual=$(sha256sum "$file" | awk '{print $1}')
    elif command -v shasum >/dev/null 2>&1; then
        actual=$(shasum -a 256 "$file" | awk '{print $1}')
    else
        warn "Neither sha256sum nor shasum available, skipping checksum verification"
        return 0
    fi

    if [ "$expected" != "$actual" ]; then
        rm -f "$file" 2>/dev/null || true
        error "Checksum verification failed for $binary_name\nExpected: $expected\nActual:   $actual"
    fi

    success "Checksum verified for $binary_name"
}

# BEGIN WSL PACKAGE INSTALLER HELPERS
is_wsl_environment() {
    local os_name="${1:-}"
    local kernel_release="${2:-}"
    local interop="${3:-}"

    [ "$os_name" = "linux" ] || return 1
    case "$kernel_release" in
        *[Mm][Ii][Cc][Rr][Oo][Ss][Oo][Ff][Tt]*) return 0 ;;
    esac
    [ -n "$interop" ]
}

validate_wsl_host_tools() {
    local tool
    for tool in cmd.exe wslpath msiexec.exe; do
        if ! command -v "$tool" >/dev/null 2>&1; then
            printf 'Error: WSL Windows package installation requires %s from Windows interoperability.\n' "$tool" >&2
            return 1
        fi
    done
}

is_absolute_windows_path() {
    local path="${1:-}"
    case "$path" in
        [A-Za-z]:[\\/]*|\\\\*) return 0 ;;
        *) return 1 ;;
    esac
}

resolve_windows_user_home() {
    local windows_home
    if ! windows_home="$(cmd.exe /d /s /c 'echo %USERPROFILE%' 2>/dev/null)"; then
        printf 'Error: WSL could not resolve the Windows user profile through cmd.exe.\n' >&2
        return 1
    fi
    windows_home="${windows_home//$'\r'/}"
    if [ -z "$windows_home" ] || [[ "$windows_home" == *$'\n'* ]] || ! is_absolute_windows_path "$windows_home"; then
        printf 'Error: WSL did not resolve an absolute Windows user profile through cmd.exe.\n' >&2
        return 1
    fi
    printf '%s\n' "$windows_home"
}

windows_msi_asset() {
    local architecture="${1:-}"
    case "$architecture" in
        x64|arm64) printf 'git-ai-windows-%s.msi\n' "$architecture" ;;
        *)
            printf 'Error: Unsupported WSL Windows architecture: %s\n' "$architecture" >&2
            return 1
            ;;
    esac
}

windows_msi_download_url() {
    local asset="$1"
    local release_tag="$2"
    if [ "$release_tag" = "latest" ]; then
        printf 'https://github.com/%s/releases/latest/download/%s\n' "$REPO" "$asset"
    else
        printf 'https://github.com/%s/releases/download/%s/%s\n' "$REPO" "$release_tag" "$asset"
    fi
}

install_windows_msi_from_wsl() {
    local architecture="$1"
    local release_tag="$2"
    local asset
    if ! asset="$(windows_msi_asset "$architecture")"; then
        return 1
    fi
    if ! validate_wsl_host_tools; then
        return 1
    fi

    local windows_home
    if ! windows_home="$(resolve_windows_user_home)"; then
        return 1
    fi
    local windows_home_linux
    if ! windows_home_linux="$(wslpath -u "$windows_home" 2>/dev/null)"; then
        printf 'Error: wslpath could not translate the Windows user profile.\n' >&2
        return 1
    fi
    windows_home_linux="${windows_home_linux//$'\r'/}"
    if [[ "$windows_home_linux" == *$'\n'* ]]; then
        printf 'Error: wslpath returned an invalid Windows user profile path.\n' >&2
        return 1
    fi
    case "$windows_home_linux" in
        /*) ;;
        *)
            printf 'Error: wslpath returned an invalid Windows user profile path.\n' >&2
            return 1
            ;;
    esac

    local windows_git_ai="$windows_home_linux/.git-ai/bin/git-ai.exe"
    if [ -f "$windows_git_ai" ]; then
        success "Git AI is already installed for the Windows user; skipping the MSI handoff."
        return 0
    fi

    if [ "$release_tag" = "local" ] && [ -z "${GIT_AI_LOCAL_MSI:-}" ]; then
        warn "Skipping the Windows MSI handoff because GIT_AI_LOCAL_MSI is not set for this local WSL install."
        return 0
    fi

    local windows_temp_dir="$windows_home_linux/AppData/Local/Temp"
    if ! mkdir -p "$windows_temp_dir" >/dev/null 2>&1; then
        printf 'Error: WSL could not access the Windows user temporary directory.\n' >&2
        return 1
    fi
    local staging_dir
    if ! staging_dir="$(mktemp -d "$windows_temp_dir/git-ai-windows-${architecture}.XXXXXX" 2>/dev/null)"; then
        printf 'Error: WSL could not create a Windows user staging directory.\n' >&2
        return 1
    fi
    local linux_msi_path="$staging_dir/$asset"

    if [ "$release_tag" = "local" ]; then
        if [ ! -f "$GIT_AI_LOCAL_MSI" ] || ! cp "$GIT_AI_LOCAL_MSI" "$linux_msi_path" >/dev/null 2>&1; then
            rmdir "$staging_dir" 2>/dev/null || true
            printf 'Error: GIT_AI_LOCAL_MSI does not identify a readable MSI file.\n' >&2
            return 1
        fi
    else
        local download_url
        download_url="$(windows_msi_download_url "$asset" "$release_tag")"
        if ! curl --fail --location --silent --show-error -o "$linux_msi_path" "$download_url"; then
            rm -f "$linux_msi_path" 2>/dev/null || true
            rmdir "$staging_dir" 2>/dev/null || true
            printf 'Error: Failed to download the Windows MSI from WSL.\n' >&2
            return 1
        fi
        verify_checksum "$linux_msi_path" "$asset"
    fi

    local windows_msi_path
    if ! windows_msi_path="$(wslpath -w "$linux_msi_path" 2>/dev/null)"; then
        rm -f "$linux_msi_path" 2>/dev/null || true
        rmdir "$staging_dir" 2>/dev/null || true
        printf 'Error: wslpath could not translate the staged Windows MSI path.\n' >&2
        return 1
    fi
    windows_msi_path="${windows_msi_path//$'\r'/}"
    if [[ "$windows_msi_path" == *$'\n'* ]] || ! is_absolute_windows_path "$windows_msi_path"; then
        rm -f "$linux_msi_path" 2>/dev/null || true
        rmdir "$staging_dir" 2>/dev/null || true
        printf 'Error: wslpath returned an invalid staged MSI path.\n' >&2
        return 1
    fi

    # Keep this at one host installer process and use the MSI's existing,
    # dedicated configuration properties instead of forwarding process env.
    local -a msi_args=(/i "$windows_msi_path" /qn /norestart)
    [ -n "${API_BASE:-}" ] && msi_args+=("API_BASE=$API_BASE")
    [ -n "${API_KEY:-}" ] && msi_args+=("API_KEY=$API_KEY")
    local install_status=0
    if msiexec.exe "${msi_args[@]}" >/dev/null 2>&1; then
        install_status=0
    else
        install_status=$?
    fi
    rm -f "$linux_msi_path" 2>/dev/null || true
    rmdir "$staging_dir" 2>/dev/null || true

    if [ "$install_status" -ne 0 ]; then
        printf 'Error: Windows Installer failed while installing Git AI from WSL (exit code %s).\n' "$install_status" >&2
        return 1
    fi
    success "Successfully installed Git AI for the Windows user from WSL."
}
# END WSL PACKAGE INSTALLER HELPERS

# Function to detect all shells with existing config files
# Returns shell configurations in format: "shell_name|config_file" (one per line)
detect_all_shells() {
    local shells=""

    # Check for bash configs (prefer .bashrc over .bash_profile)
    if [ -f "$HOME/.bashrc" ]; then
        shells="${shells}bash|$HOME/.bashrc\n"
    elif [ -f "$HOME/.bash_profile" ]; then
        shells="${shells}bash|$HOME/.bash_profile\n"
    fi

    # Check for zsh config
    if [ -f "$HOME/.zshrc" ]; then
        shells="${shells}zsh|$HOME/.zshrc\n"
    fi

    # Check for fish config
    if [ -f "$HOME/.config/fish/config.fish" ]; then
        shells="${shells}fish|$HOME/.config/fish/config.fish\n"
    fi

    # If no configs found, fall back to $SHELL detection and create config for that shell only
    if [ -z "$shells" ]; then
        local login_shell=""
        if [ -n "${SHELL:-}" ]; then
            login_shell=$(basename "$SHELL")
        fi
        case "$login_shell" in
            fish)
                shells="fish|$HOME/.config/fish/config.fish"
                ;;
            zsh)
                shells="zsh|$HOME/.zshrc"
                ;;
            bash|*)
                shells="bash|$HOME/.bashrc"
                ;;
        esac
    fi

    # Remove trailing newline and output
    printf '%b' "$shells" | sed '/^$/d'
}

# ============================================================
# Warn when installing as root/sudo (not recommended).
# Running as root creates files that normal-user processes
# cannot access, causing persistent daemon lock failures.
# ============================================================
if [ "$(id -u)" = "0" ] && [ "${GIT_AI_ALLOW_SUPERUSER:-}" != "1" ]; then
    # Auto-allow in CI environments, MDM deployments (JAMF, etc.),
    # and daemon-triggered self-updates (GIT_AI_DAEMON_UPGRADE is set internally by the upgrade command)
    IS_CI_OR_MDM=false
    if [ -n "${CI:-}" ] || [ -n "${GITHUB_ACTIONS:-}" ] || [ -n "${GITLAB_CI:-}" ] \
        || [ -n "${JENKINS_URL:-}" ] || [ -n "${BUILDKITE:-}" ] || [ -n "${CIRCLECI:-}" ] \
        || [ -n "${CODEBUILD_BUILD_ID:-}" ] || [ -n "${AGENT_OS:-}" ] \
        || [ -n "${KUBERNETES_SERVICE_HOST:-}" ] || [ -n "${INSTALL_USER:-}" ] \
        || [ -n "${GIT_AI_DAEMON_UPGRADE:-}" ] \
        || [ -n "${container:-}" ] || [ -f "/.dockerenv" ]; then
        IS_CI_OR_MDM=true
    fi

    if [ "$IS_CI_OR_MDM" = "false" ]; then
        echo ""
        echo -e "${YELLOW}Warning: installing git-ai as root/sudo is not recommended.${NC}"
        echo ""
        echo "Running with elevated privileges creates files owned by root that become"
        echo "inaccessible to your normal user account, causing persistent daemon lock"
        echo "failures. A future version may refuse to install in this configuration."
        echo ""
        echo "To suppress this warning, either:"
        echo "  - Run this installer as your normal user (recommended), or"
        echo "  - Set GIT_AI_ALLOW_SUPERUSER=1"
        echo ""
    fi
    # Propagate to child git-ai invocations (install-hooks, exchange-nonce, login)
    export GIT_AI_ALLOW_SUPERUSER=1
fi

# Detect OS and architecture
OS=$(uname -s | tr '[:upper:]' '[:lower:]')
ARCH=$(uname -m)


# Map architecture to binary name
case $ARCH in
    "x86_64")
        ARCH="x64"
        ;;
    "aarch64"|"arm64")
        ARCH="arm64"
        ;;
    *)
        error "Unsupported architecture: $ARCH"
        ;;
esac

# Map OS to binary name
case $OS in
    "darwin")
        OS="macos"
        ;;
    "linux")
        OS="linux"
        ;;
    *)
        error "Unsupported operating system: $OS"
        ;;
esac

# Determine binary name
BINARY_NAME="git-ai-${OS}-${ARCH}"

# Determine release tag
# Priority: 1. Local binary override, 2. Pinned version (for release builds), 3. Environment variable, 4. "latest"
if [ -n "${GIT_AI_LOCAL_BINARY:-}" ]; then
    RELEASE_TAG="local"
    DOWNLOAD_URL=""
elif [ "$PINNED_VERSION" != "__VERSION_PLACEHOLDER__" ]; then
    # Version-pinned install script from a release
    RELEASE_TAG="$PINNED_VERSION"
    DOWNLOAD_URL="https://github.com/${REPO}/releases/download/${RELEASE_TAG}/${BINARY_NAME}"
elif [ -n "${GIT_AI_RELEASE_TAG:-}" ] && [ "${GIT_AI_RELEASE_TAG:-}" != "latest" ]; then
    # Environment variable override
    RELEASE_TAG="$GIT_AI_RELEASE_TAG"
    DOWNLOAD_URL="https://github.com/${REPO}/releases/download/${RELEASE_TAG}/${BINARY_NAME}"
else
    # Default to latest
    RELEASE_TAG="latest"
    DOWNLOAD_URL="https://github.com/${REPO}/releases/latest/download/${BINARY_NAME}"
fi

WSL_KERNEL_RELEASE=""
if [ -r /proc/sys/kernel/osrelease ]; then
    IFS= read -r WSL_KERNEL_RELEASE < /proc/sys/kernel/osrelease || true
fi
if is_wsl_environment "$OS" "$WSL_KERNEL_RELEASE" "${WSL_INTEROP:-}"; then
    if ! install_windows_msi_from_wsl "$ARCH" "$RELEASE_TAG"; then
        error "Windows MSI installation from WSL failed; fix the prerequisite above and retry"
    fi
fi

# git-ai's home (config, data, install manifest): GIT_AI_HOME or ~/.git-ai.
GIT_AI_HOME="${GIT_AI_HOME:-$HOME/.git-ai}"
GIT_AI_HOME="${GIT_AI_HOME%/}"
# The binary goes to $GIT_AI_HOME/bin with a ~/.local/bin symlink, or to
# GIT_AI_INSTALL_DIR as a regular file with no symlink.
DEFAULT_INSTALL_DIR="$GIT_AI_HOME/bin"
INSTALL_DIR="${GIT_AI_INSTALL_DIR:-$DEFAULT_INSTALL_DIR}"
INSTALL_DIR="${INSTALL_DIR%/}"
for dir in "$GIT_AI_HOME" "$INSTALL_DIR"; do
    case "$dir" in
        /*) ;;
        *) error "GIT_AI_HOME and GIT_AI_INSTALL_DIR must be absolute paths" ;;
    esac
done

# Create directory if it doesn't exist
mkdir -p "$INSTALL_DIR"

# Download and install
TMP_FILE="${INSTALL_DIR}/git-ai.tmp.$$"
if [ -n "${GIT_AI_LOCAL_BINARY:-}" ]; then
    echo "Using local git-ai binary (release: ${RELEASE_TAG})..."
    if [ ! -f "$GIT_AI_LOCAL_BINARY" ]; then
        error "Local binary not found at $GIT_AI_LOCAL_BINARY"
    fi
    cp "$GIT_AI_LOCAL_BINARY" "$TMP_FILE"
else
    echo "Downloading git-ai (release: ${RELEASE_TAG})..."
    if ! curl --fail --location --silent --show-error -o "$TMP_FILE" "$DOWNLOAD_URL"; then
        rm -f "$TMP_FILE" 2>/dev/null || true
        error "Failed to download binary (HTTP error)"
    fi
fi

# Basic validation: ensure file is not empty
if [ ! -s "$TMP_FILE" ]; then
    rm -f "$TMP_FILE" 2>/dev/null || true
    error "Downloaded file is empty"
fi

# Verify checksum if embedded (release builds only)
verify_checksum "$TMP_FILE" "$BINARY_NAME"

mv -f "$TMP_FILE" "${INSTALL_DIR}/git-ai"

# Make executable
chmod +x "${INSTALL_DIR}/git-ai"

# Remove quarantine attribute on macOS
if [ "$OS" = "macos" ]; then
    xattr -d com.apple.quarantine "${INSTALL_DIR}/git-ai" 2>/dev/null || true
fi

# Create ~/.local/bin/git-ai symlink for systems where ~/.local/bin is already on PATH.
# A custom GIT_AI_INSTALL_DIR gets no symlink.
LOCAL_BIN_DIR="$HOME/.local/bin"
SYMLINK_CREATED=false
if [ "$INSTALL_DIR" = "$DEFAULT_INSTALL_DIR" ] && [ "$INSTALL_DIR" != "$LOCAL_BIN_DIR" ]; then
    if mkdir -p "$LOCAL_BIN_DIR" 2>/dev/null && ln -sf "${INSTALL_DIR}/git-ai" "${LOCAL_BIN_DIR}/git-ai" 2>/dev/null; then
        success "Created symlink at ${LOCAL_BIN_DIR}/git-ai"
        SYMLINK_CREATED=true
    else
        warn "Failed to create ~/.local/bin/git-ai symlink. This is non-fatal."
    fi
fi

success "Successfully installed git-ai into ${INSTALL_DIR}"
success "You can now run 'git-ai' from your terminal"

# Print installed version
INSTALLED_VERSION=$(${INSTALL_DIR}/git-ai --version 2>&1 || echo "unknown")
echo "Installed git-ai ${INSTALLED_VERSION}"

# Login user with install token if provided
NEED_LOGIN=false
if [ -n "${INSTALL_NONCE:-}" ] && [ -n "${API_BASE:-}" ]; then
    if ! ${INSTALL_DIR}/git-ai exchange-nonce; then
        NEED_LOGIN=true
    fi
fi

# Write the base install manifest (binary_path + symlinks) BEFORE running
# install-hooks so the binary can load/merge/save its own fields (git_config_keys,
# agent_hooks) on top without any python dependency.
MANIFEST_PATH="$GIT_AI_HOME/install-manifest.json"
SYMLINKS_JSON="[]"
if [ "$SYMLINK_CREATED" = "true" ]; then
    SYMLINKS_JSON="[\"${LOCAL_BIN_DIR}/git-ai\"]"
fi
mkdir -p "$(dirname "$MANIFEST_PATH")"
printf '{"version":1,"binary_path":"%s","symlinks":%s,"rc_files":[]}\n' \
    "${INSTALL_DIR}/git-ai" "$SYMLINKS_JSON" > "$MANIFEST_PATH"

echo "Setting up IDE/agent hooks..."
if ! ${INSTALL_DIR}/git-ai install-hooks; then
    warn "Warning: Failed to set up IDE/agent hooks. Please try running 'git-ai install-hooks' manually."
else
    success "Successfully set up IDE/agent hooks"
fi

# Add to PATH in all detected shell configurations using fenced blocks.
# The fence markers (# >>> git-ai >>> / # <<< git-ai <<<) let `git-ai uninstall`
# remove the block exactly without touching the rest of the file.
# Skipped when git-ai is already on PATH, or entirely with GIT_AI_NO_MODIFY_PATH=1.
path_contains() {
    case ":${PATH:-}:" in
        *":$1:"*) return 0 ;;
    esac
    return 1
}
MODIFY_PATH=true
PATH_SKIP_REASON=""
if [ "${GIT_AI_NO_MODIFY_PATH:-}" = "1" ]; then
    MODIFY_PATH=false
    PATH_SKIP_REASON="GIT_AI_NO_MODIFY_PATH=1: shell config files were not changed. Make sure $INSTALL_DIR is on PATH."
elif path_contains "$INSTALL_DIR" || { [ "$SYMLINK_CREATED" = "true" ] && path_contains "$LOCAL_BIN_DIR"; }; then
    MODIFY_PATH=false
    PATH_SKIP_REASON="git-ai is already on PATH: shell config files were not changed."
fi
FENCE_OPEN="# >>> git-ai >>>"
FENCE_CLOSE="# <<< git-ai <<<"
SHELLS_CONFIGURED=""
SHELLS_ALREADY_CONFIGURED=""
CREATED_SHELL_PATHS=""
MANIFEST_RC_FILES=""
# RC_FILES_JSON is built in the loop below (not in a pipeline subshell, which
# would cause variable assignments to be lost when the subshell exits).
RC_FILES_JSON="[]"
_rc_first=true

while IFS='|' read -r shell_name config_file; do
    [ -z "$shell_name" ] && continue
    # Without rc edits, only record files that already carry the PATH block.
    if [ "$MODIFY_PATH" = "false" ] && ! grep -qsF "$INSTALL_DIR" "$config_file"; then
        continue
    fi

    # Generate shell-appropriate PATH command
    if [ "$shell_name" = "fish" ]; then
        path_cmd="fish_add_path -g \"$INSTALL_DIR\""
        # Create fish config directory if it doesn't exist (for fallback case)
        config_dir="$(dirname "$config_file")"
        if [ ! -d "$config_dir" ]; then
            mkdir -p "$config_dir"
            CREATED_SHELL_PATHS="${CREATED_SHELL_PATHS}${config_dir}\n"
        fi
    else
        path_cmd="export PATH=\"$INSTALL_DIR:\$PATH\""
    fi

    # Create config file if it doesn't exist (for fallback case when no configs found)
    if [ ! -f "$config_file" ]; then
        CREATED_SHELL_PATHS="${CREATED_SHELL_PATHS}${config_file}\n"
    fi
    touch "$config_file"

    # Append fenced block if not already present (check for fence open marker OR legacy marker)
    if ! grep -qsF "$INSTALL_DIR" "$config_file"; then
        printf '\n%s\n%s\n%s\n' "$FENCE_OPEN" "$path_cmd" "$FENCE_CLOSE" >> "$config_file"
        SHELLS_CONFIGURED="${SHELLS_CONFIGURED}${shell_name}|${config_file}\n"
        MANIFEST_RC_FILES="${MANIFEST_RC_FILES}${config_file}\n"
    else
        SHELLS_ALREADY_CONFIGURED="${SHELLS_ALREADY_CONFIGURED}${shell_name}|${config_file}\n"
        MANIFEST_RC_FILES="${MANIFEST_RC_FILES}${config_file}\n"
    fi

    # Build RC_FILES_JSON here (same shell — not a pipeline subshell) so that
    # the variable update is visible after the loop.
    if [ "$_rc_first" = "true" ]; then
        RC_FILES_JSON="[{\"path\":\"${config_file}\"}"
        _rc_first=false
    else
        RC_FILES_JSON="${RC_FILES_JSON},{\"path\":\"${config_file}\"}"
    fi
done <<< "$(detect_all_shells)"
[ "$_rc_first" = "false" ] && RC_FILES_JSON="${RC_FILES_JSON}]"

# Display results to user
if [ -n "$SHELLS_CONFIGURED" ]; then
    echo ""
    echo "Updated shell configurations:"
    printf '%b' "$SHELLS_CONFIGURED" | while IFS='|' read -r shell_name config_file; do
        [ -z "$shell_name" ] && continue
        success "  ✓ $config_file"
    done

    echo ""
    echo "To apply changes immediately:"
    printf '%b' "$SHELLS_CONFIGURED" | while IFS='|' read -r shell_name config_file; do
        [ -z "$shell_name" ] && continue
        if [ "$shell_name" = "fish" ]; then
            echo "  - For fish: source $config_file"
        else
            echo "  - For $shell_name: source $config_file"
        fi
    done
fi

if [ -n "$SHELLS_ALREADY_CONFIGURED" ]; then
    echo ""
    echo "Already configured (no changes needed):"
    printf '%b' "$SHELLS_ALREADY_CONFIGURED" | while IFS='|' read -r shell_name config_file; do
        [ -z "$shell_name" ] && continue
        echo "  ✓ $config_file"
    done
fi

if [ "$MODIFY_PATH" = "false" ]; then
    echo ""
    echo "$PATH_SKIP_REASON"
elif [ -z "$SHELLS_CONFIGURED" ] && [ -z "$SHELLS_ALREADY_CONFIGURED" ]; then
    echo ""
    echo "Could not detect any shell config files."
    echo "Please add the following line to your shell config and restart:"
    echo "  export PATH=\"$INSTALL_DIR:\$PATH\""
fi

# Fix file ownership when running as root for a different user (MDM deployments)
if [ "$(id -u)" = "0" ] && [ -n "$INSTALL_USER" ]; then
    chown -R "$INSTALL_USER" "$GIT_AI_HOME" "$HOME/.git-ai" 2>/dev/null || true
    chown "$INSTALL_USER" "${INSTALL_DIR}/git-ai" 2>/dev/null || true
    if [ -n "$CREATED_SHELL_PATHS" ]; then
        printf '%b' "$CREATED_SHELL_PATHS" | while IFS= read -r created_path; do
            [ -z "$created_path" ] && continue
            chown "$INSTALL_USER" "$created_path" 2>/dev/null || true
        done
    fi
fi

# Merge rc_files into the manifest that install-hooks already updated with its
# own fields (git_config_keys, agent_hooks).  The binary's load/merge/save
# ensures no field is lost; here we only need to add rc_files.
if command -v python3 >/dev/null 2>&1 || command -v python >/dev/null 2>&1; then
    PY=$(command -v python3 2>/dev/null || command -v python)
    "$PY" - "$MANIFEST_PATH" "$RC_FILES_JSON" <<'PYEOF'
import json, sys
path, rc_arg = sys.argv[1], sys.argv[2]
with open(path) as f:
    m = json.load(f)
existing_rc = {e["path"] for e in m.get("rc_files", [])}
for e in json.loads(rc_arg):
    if e["path"] not in existing_rc:
        m.setdefault("rc_files", []).append(e)
        existing_rc.add(e["path"])
with open(path, "w") as f:
    json.dump(m, f, indent=2)
PYEOF
else
    # No python — patch rc_files field in place with a fresh read/write.
    # The binary already wrote git_config_keys/agent_hooks; rewrite with rc_files added.
    # Note: this plain overwrite preserves binary_path/symlinks but drops agent fields
    # if python is absent. Users without python should run 'git-ai install-hooks' again.
    if [ -f "$MANIFEST_PATH" ]; then
        # Read existing fields we must preserve (binary_path and symlinks were written above).
        EXISTING_BINARY=$(grep -o '"binary_path":"[^"]*"' "$MANIFEST_PATH" | head -1 | cut -d'"' -f4 || true)
        EXISTING_SYMLINKS=$(grep -o '"symlinks":\[[^]]*\]' "$MANIFEST_PATH" | head -1 | sed 's/"symlinks"://' || true)
        [ -z "$EXISTING_BINARY" ] && EXISTING_BINARY="${INSTALL_DIR}/git-ai"
        [ -z "$EXISTING_SYMLINKS" ] && EXISTING_SYMLINKS="$SYMLINKS_JSON"
        printf '{"version":1,"binary_path":"%s","symlinks":%s,"rc_files":%s}\n' \
            "$EXISTING_BINARY" "$EXISTING_SYMLINKS" "$RC_FILES_JSON" > "$MANIFEST_PATH"
    fi
fi

echo ""
echo -e "${YELLOW}Close and reopen your terminal and IDE sessions to use git-ai.${NC}"

# If nonce exchange failed, run interactive login
if [ "$NEED_LOGIN" = true ]; then
    echo ""
    echo "Launching login..."
    ${INSTALL_DIR}/git-ai login
fi
