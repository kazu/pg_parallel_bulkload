# Run by sh -e in the builders: rustup-init at a fixed version, checked
# against its sha256 and kept from updating itself, then the toolchain
# /rust-toolchain.toml names.
v=1.29.3
curl --proto '=https' --tlsv1.2 -sSfo /tmp/rustup-init \
    "https://static.rust-lang.org/rustup/archive/$v/x86_64-unknown-linux-gnu/rustup-init"
echo 'b1c8cb14e30889e7e2999e6b69e62d9e9b9ffc0f4df8180564d306d9680e6c55  /tmp/rustup-init' | sha256sum -c -
chmod +x /tmp/rustup-init
/tmp/rustup-init -y --default-toolchain none
rustup set auto-self-update disable
rustup toolchain install
rustup --version | grep -F "rustup $v ("
