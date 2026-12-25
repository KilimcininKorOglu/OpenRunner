# Hızlı Başlangıç

Bu kılavuz Linux (`x64` veya `arm64`), Apple Silicon macOS (`arm64`) veya Windows (`x64` veya `arm64`) üzerinde OpenRunner'ı birkaç dakikada kurup kayıt eklemenizi ve ilk job'ı çalıştırmanızı sağlar.

## Ön Koşullar

- Runner registration token oluşturabileceğiniz bir `github.com` repository, organization veya enterprise.
- İndirilen release binary'sinin imzasını doğrulamak için `minisign`.
- İsteğe bağlı: Workflow'larınız `container:`, `services:` veya Docker/Dockerfile action kullanıyorsa Docker. Varsayılan `auto` çalışma modunda düz job'lar Docker olmadan doğrudan host üzerinde çalışır.

!!! tip "Debian, Ubuntu, RHEL, AlmaLinux ve Fedora"
    Her release'te `.deb` ve `.rpm` paketleri de vardır. Tek komut OpenRunner'ı kurar ve servisi başlatır, siz [3. adımdan](#3-kayt-ekleyin) devam edersiniz. Bkz. [Linux Paketleri](installation.tr.md#linux-paketleri-deb-ve-rpm).

!!! tip "Homebrew ile macOS"
    `brew install --cask KilimcininKorOglu/tap/openrunner` komutu OpenRunner'ı kurar ve servisi başlatır, siz [3. adımdan](#3-kayt-ekleyin) devam edersiniz. Bkz. [Homebrew](installation.tr.md#homebrew).

!!! tip "Windows"
    Release'teki `install.ps1` OpenRunner'ı kurar ve servisi başlatır, siz [3. adımdan](#3-kayt-ekleyin) devam edersiniz. Bkz. [Windows](installation.tr.md#windows).

## 1. Release Binary'sini İndirin ve Doğrulayın

GitHub Releases sayfasından sisteminize uygun binary'yi (`openrunner-linux-x64`, `openrunner-linux-arm64` veya `openrunner-darwin-arm64`), `.minisig` imza dosyasını, `SHA256SUMS` dosyasını ve `SHA256SUMS.minisig` dosyasını indirin.

Gömülü OpenRunner public key'i ile checksum ve imzayı doğrulayın:

=== "Linux (`x64` / `arm64`)"

    ```sh
    minisign -Vm SHA256SUMS -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
    sha256sum -c SHA256SUMS --ignore-missing
    minisign -Vm openrunner-linux-x64 -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
    chmod +x openrunner-linux-x64
    ```

=== "macOS (Apple Silicon)"

    ```sh
    minisign -Vm SHA256SUMS -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
    shasum -a 256 -c SHA256SUMS --ignore-missing
    minisign -Vm openrunner-darwin-arm64 -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
    chmod +x openrunner-darwin-arm64
    ```

Linux ARM64 makinelerde `openrunner-linux-x64` yerine `openrunner-linux-arm64` kullanın.

## 2. Sistem Dosyalarını ve Servisi Kurun

İki kurulum script'i de diske yazmadan önce yapılacak işlemleri görebilmeniz için varsayılan olarak dry-run modunda çalışır. Hazır olduğunuzda `--apply` flag'ini ekleyin.

=== "Linux (`systemd`)"

    ```sh
    sudo deploy/install.sh --binary ./openrunner-linux-x64 --version <sürüm>
    sudo deploy/install.sh --binary ./openrunner-linux-x64 --version <sürüm> --apply
    ```

    Bu komut `openrunner` sistem kullanıcısını oluşturur (`docker` grubu varsa gruba ekler), `/etc/openrunner/config.toml` (`0600`) dosyasını oluşturur, `/var/lib/openrunner/versions/<sürüm>/openrunner` dosyasını kurar, `/usr/local/bin/openrunner` symlink'ini oluşturur, SELinux enforcing ise `bin_t` etiketini uygular ve `openrunner.service` unit dosyasını yükler.

=== "macOS (`LaunchAgent`)"

    ```sh
    deploy/install-macos.sh --binary ./openrunner-darwin-arm64 --version <sürüm>
    deploy/install-macos.sh --binary ./openrunner-darwin-arm64 --version <sürüm> --apply
    ```

    Bu komut `$HOME/.local/share/openrunner/versions/<sürüm>/openrunner` dosyasını kurar, `$HOME/.config/openrunner/config.toml` (`0600`) dosyasını yazar, `$HOME/.local/bin/openrunner` symlink'ini oluşturur ve `com.openrunner.agent` servisini yükler.

## 3. Kayıt Ekleyin

GitHub arayüzünden (**Settings -> Actions -> Runners -> New self-hosted runner**) bir registration token alın ve runner'ı kaydedin:

=== "Linux (`systemd`)"

    ```sh
    sudo -u openrunner openrunner configure \
      --unattended \
      --url https://github.com/<org>/<repo> \
      --token <token> \
      --registration <ad>
    ```

=== "macOS (`LaunchAgent`)"

    ```sh
    OPENRUNNER_CONFIG="$HOME/.config/openrunner/config.toml" \
      "$HOME/.local/bin/openrunner" configure \
      --unattended \
      --url https://github.com/<org>/<repo> \
      --token <token> \
      --registration <ad>
    ```

=== "Windows"

    Yönetici olarak açtığınız PowerShell'de:

    ```powershell
    openrunner configure --unattended --url https://github.com/<org>/<repo> --token <token> --registration <ad>
    ```

Farklı bir `--registration <ad>` değeriyle `configure` komutunu tekrar çalıştırarak ek kayıtlar ekleyebilirsiniz. Aynı `data_dir` altındaki tüm kayıtlar tek bir OpenRunner süreci tarafından yönetilir. Çalışan servis yeni kaydı birkaç saniye içinde alır, yeniden başlatma gerekmez.

## 4. Servisi Başlatın

=== "Linux (`systemd`)"

    ```sh
    sudo systemctl enable --now openrunner
    sudo systemctl status openrunner
    ```

=== "macOS (`LaunchAgent`)"

    ```sh
    launchctl kickstart -k "gui/$(id -u)/com.openrunner.agent"
    launchctl print "gui/$(id -u)/com.openrunner.agent"
    ```

=== "Windows"

    `install.ps1` servisi zaten başlattı:

    ```powershell
    openrunner status
    ```

GitHub'da (**Settings -> Actions -> Runners**) runner'ın **Idle** durumunda göründüğünü ve `openrunner` label'ını taşıdığını doğrulayın.

## 5. Test Workflow'u Çalıştırın

Kayıtlı repository'de `.github/workflows/openrunner-smoke.yml` dosyası oluşturun:

```yaml
name: OpenRunner smoke test
on: workflow_dispatch

jobs:
  smoke:
    runs-on: [self-hosted, openrunner]
    steps:
      - uses: actions/checkout@v4
      - run: echo "Running on ${{ runner.os }} ${{ runner.arch }}"
```

## Sonraki Adımlar

- `execution_mode`, `cache_max_size` veya `metrics_listen` ayarları için [Yapılandırma](configuration.tr.md) sayfasını inceleyin.
- `auto`, `host` ve `container` modlarının host veya Docker kararını nasıl verdiğini görmek için [Çalışma Modları](execution-modes.tr.md) sayfasını okuyun.
- Fork pull request koruması ve job hook'ları için [Güvenlik ve Hook'lar](security-and-hooks.tr.md) sayfasına geçin.
