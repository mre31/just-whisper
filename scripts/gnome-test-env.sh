# Shared, temporary GNOME profile. Run Shell under dbus-run-session.
sandbox=$(mktemp -d)
cleanup() {
    # The document portal may still be unmounting its private runtime directory.
    for _ in {1..10}; do
        rm -rf --one-file-system -- "$sandbox" 2>/dev/null && return
        sleep 0.1
    done
    rm -rf --one-file-system -- "$sandbox"
}
trap cleanup EXIT
unset DISPLAY WAYLAND_DISPLAY SESSION_MANAGER DBUS_SESSION_BUS_ADDRESS
export HOME="$sandbox" XDG_RUNTIME_DIR="$sandbox/runtime" GSETTINGS_BACKEND=keyfile
export XDG_DATA_HOME="$sandbox/data" XDG_CONFIG_HOME="$sandbox/config" XDG_CACHE_HOME="$sandbox/cache"
export XDG_STATE_HOME="$sandbox/state"
extension="$XDG_DATA_HOME/gnome-shell/extensions/just-whisper@local"
mkdir -m700 "$XDG_RUNTIME_DIR"
mkdir -p "$extension"
gsettings set org.gnome.shell enabled-extensions "['just-whisper@local']"
