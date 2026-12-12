# Kurulum

OpenRunner; Linux ve Apple Silicon macOS için önceden derlenmiş release binary'leri, `systemd` ve `LaunchAgent` kurulum script'leri ile kaynaktan derleme hedefleri sunar.

## Release Artifact'ları

Her GitHub Release aşağıdaki dosyaları yayınlar:

| Dosya | Hedef | Notlar |
| --- | --- | --- |
| `openrunner-linux-x64` | Linux `x86_64` | Statik `musl` ELF binary |
| `openrunner-linux-arm64` | Linux `aarch64` | Statik `musl` ELF binary |
| `openrunner-darwin-arm64` | macOS `arm64` | Apple Silicon 64-bit Mach-O binary |
| `openrunner-<target>.minisig` | İmza | Her binary için `minisign` imzası |
| `SHA256SUMS` | Checksum | Yayınlanan tüm binary'lerin SHA-256 özetleri |
| `SHA256SUMS.minisig` | İmza | `SHA256SUMS` dosyasının `minisign` imzası |

### İndirilen Dosyaları Doğrulama

Hem `SHA256SUMS` dosyasını hem de hedef binary imzasını gömülü OpenRunner release public key'i (`RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy`) ile doğrulayın:

```sh
minisign -Vm SHA256SUMS -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
sha256sum -c SHA256SUMS --ignore-missing
minisign -Vm openrunner-linux-x64 -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
```

macOS üzerinde `sha256sum` yerine `shasum -a 256` kullanın ve `openrunner-linux-x64` yerine `openrunner-darwin-arm64` verin.

## Linux (`systemd`)

Binary'yi, dizinleri, config dosyasını ve `systemd` unit dosyasını kurmak için `deploy/install.sh` script'ini kullanın. Script varsayılan olarak dry-run modunda çalışır ve yalnız `--apply` verildiğinde diske yazar.

```sh
sudo deploy/install.sh --binary ./openrunner-linux-x64 --version <sürüm> --apply
```

### `deploy/install.sh` Seçenekleri

| Seçenek | Varsayılan | Amaç |
| --- | --- | --- |
| `--apply` | Kapalı (dry-run) | Dosya sistemi, kullanıcı, SELinux ve `systemd` değişikliklerini uygular |
| `--binary PATH` | Zorunlu | Derlenmiş çalıştırılabilir `openrunner` binary yolu |
| `--version VERSION` | Script varsayılanı | `<data_dir>/versions/` altındaki alt dizin adı (`A-Za-z0-9._-`) |
| `--config-dir DIR` | `/etc/openrunner` | `config.toml` dizini (`0750`, config dosyası `0600` ile yazılır) |
| `--data-dir DIR` | `/var/lib/openrunner` | `versions/`, `registrations/`, `_work/`, `_actions/` ve `externals/` dizini |
| `--bin-link PATH` | `/usr/local/bin/openrunner` | `<data_dir>/versions/<sürüm>/openrunner` dosyasına atomik symlink |
| `--unit-dir DIR` | `/etc/systemd/system` | `openrunner.service` hedef dizini |
| `--no-user` | Kapalı | `openrunner` kullanıcısı oluşturmayı ve `chown` adımını atlar |
| `--no-systemd` | Kapalı | `openrunner.service` kopyalamayı ve `systemctl daemon-reload` adımını atlar |

### `deploy/install.sh` Neler Yapar

1. `--no-user` verilmediyse `openrunner` sistem kullanıcısını ve grubunu (`<data_dir>` ev dizini, `/usr/sbin/nologin` shell) oluşturur.
2. Makinede `docker` grubu varsa `openrunner` kullanıcısını `docker` grubuna ekler. Docker isteğe bağlıdır; Docker olmayan makinelerde düz job'lar `auto` veya `host` modunda çalışmaya devam eder.
3. `<config_dir>`, `<data_dir>`, `<data_dir>/versions` ve `<data_dir>/versions/<sürüm>` dizinlerini `0750` izniyle oluşturur.
4. Binary'yi `<data_dir>/versions/<sürüm>/openrunner` konumuna atomik olarak (`0755`) kopyalar ve henüz yoksa başlangıç `<config_dir>/config.toml` (`0600`) dosyasını yazar.
5. SELinux enforcing çalışan makinelerde (`selinuxenabled` başarılıysa) `systemd`'nin sürüm dizinindeki binary'leri çalıştırabilmesi için `<data_dir>/versions` dizinini `bin_t` olarak etiketler. `root` olarak çalışırken `semanage` ve `restorecon` mevcutsa (`policycoreutils-python-utils`) kalıcı context kuralı ekleyip `restorecon -RF` çalıştırır; aksi halde `chcon -R -t bin_t` uygular.
6. `--bin-link` yolunu kurulan binary'ye atomik olarak bağlar.
7. `--no-systemd` verilmediyse `deploy/openrunner.service` dosyasını `--unit-dir` dizinine kurar ve `systemd` yapılandırmasını yeniden yükler.

### Linux Üzerinde Kayıt ve Etkinleştirme

`openrunner` kullanıcısı olarak bir veya daha fazla hedef ekleyin, sonra servisi etkinleştirip başlatın:

```sh
sudo -u openrunner openrunner configure --unattended --url https://github.com/<org>/<repo> --token <token> --registration <ad>
sudo systemctl enable --now openrunner
```

Unit dosyası `ExecStart=/usr/local/bin/openrunner run` komutunu `openrunner:openrunner` kullanıcısıyla ve `ProtectSystem=strict`, `ProtectHome=true`, `ReadWritePaths=/var/lib/openrunner`, `NoNewPrivileges=true`, `PrivateTmp=true` sertleştirmeleriyle çalıştırır. Özel bir `--data-dir` veya `--bin-link` seçerseniz kurulu `openrunner.service` dosyasını buna göre güncelleyin.

## macOS (Apple Silicon, `LaunchAgent`)

OpenRunner'ı kullanıcı `LaunchAgent` servisi olarak kurmak için `deploy/install-macos.sh` script'ini kullanın. Script `--apply` verilmedikçe dry-run çalışır.

```sh
deploy/install-macos.sh --binary ./openrunner-darwin-arm64 --version <sürüm> --apply
```

### `deploy/install-macos.sh` Seçenekleri

| Seçenek | Varsayılan | Amaç |
| --- | --- | --- |
| `--apply` | Kapalı (dry-run) | Binary, config, symlink, plist yazar ve `launchctl` ile yükler |
| `--binary PATH` | Zorunlu | Apple Silicon `openrunner` binary yolu |
| `--version VERSION` | Script varsayılanı | `<data_dir>/versions/` altındaki alt dizin adı |
| `--config-dir DIR` | `$HOME/.config/openrunner` | `config.toml` (`0600`) dizini |
| `--data-dir DIR` | `$HOME/.local/share/openrunner` | Runner veri dizini |
| `--bin-link PATH` | `$HOME/.local/bin/openrunner` | `openrunner update` komutunun güncelleyeceği symlink yolu |
| `--agent-dir DIR` | `$HOME/Library/LaunchAgents` | `<label>.plist` hedef dizini |
| `--log-dir DIR` | `$HOME/Library/Logs/openrunner` | `openrunner.out.log` ve `openrunner.err.log` dizini |
| `--label LABEL` | `com.openrunner.agent` | `LaunchAgent` label adı |
| `--no-launchctl` | Kapalı | `launchctl bootout` ve `launchctl bootstrap` adımlarını atlar |

### macOS Üzerinde Kayıt ve Yönetim

`deploy/install-macos.sh` script'i `$HOME/.config/openrunner/config.toml` içine `data_dir` ve `bin_link` yazar ve `LaunchAgent` ortamında `OPENRUNNER_CONFIG` ayarlar. Manuel CLI komutlarında aynı config yolunu verin:

```sh
OPENRUNNER_CONFIG="$HOME/.config/openrunner/config.toml" "$HOME/.local/bin/openrunner" configure \
  --unattended \
  --url https://github.com/<org>/<repo> \
  --token <token> \
  --registration <ad>
launchctl kickstart -k "gui/$(id -u)/com.openrunner.agent"
```

Yararlı `LaunchAgent` komutları:

- Config veya binary güncellemesinden sonra yeniden başlatma: `launchctl kickstart -k "gui/$(id -u)/com.openrunner.agent"`
- Servisi durdurup kaldırma: `launchctl bootout "gui/$(id -u)/com.openrunner.agent"`
- Logları izleme: `tail -f "$HOME/Library/Logs/openrunner/openrunner.out.log" "$HOME/Library/Logs/openrunner/openrunner.err.log"`

## Kaynaktan Derleme

OpenRunner, Rust toolchain sürümünü `rust-toolchain.toml` ile sabitler ve derleme sırasında statik ICU4C kütüphanesini (`crates/openrunner-icu`) build eder.

### Host Build ve Test Paketi

```sh
make build
make check
```

`make check` komutu biçim kontrolü (`cargo fmt --all --check`), Clippy (`-D warnings`), tüm workspace testleri, cyclomatic complexity denetimi (`lizard -C 10`) ve capture aracı kontrollerini (`ruff`, Python `unittest`, `pyright`) çalıştırır.

### Statik Linux Release Binary'leri (`x64` ve `arm64`)

```sh
make musl
```

`make musl` hedefi için `cargo-zigbuild` ve `tools/icu/build.sh` içindeki `zig_pin` sürümü gerekir (`uv tool install ziglang==<zig_pin>`, veya bu paketi taşıyan python yolunu `ZIG_PYTHON` ile verin). Mutlaka sabitlenen Zig sürümünü kullanın; çünkü daha yeni Zig sürümlerinin musl hedeflerine verdiği malloc boşaltılan heap sayfalarını geri tutar ve runner belleği her job sonrasında büyür.

### Apple Silicon macOS Release Binary'si

Apple Silicon macOS makinede doğrudan çalıştırın:

```sh
tools/icu/build.sh aarch64-apple-darwin
cargo build --release --target aarch64-apple-darwin
```
