# OpenRunner

[English](README.md)

OpenRunner, GitHub Actions için Rust ile yazılmış açık kaynak bir self-hosted runner'dır.

OpenRunner geliştirmenin ilk aşamasındadır. Henüz job çalıştıramaz.

## Hedefler

- Tek süreç, birçok repository, organization ve enterprise kaydına hizmet verir.
- Runner job beklerken az bellek kullanır.
- Her job yeni bir Docker container'ında çalışır. Job bitince container silinir.
- x64 ve arm64 üzerinde Linux.
- github.com.

## Repository yapısı

- `crates/openrunner-protocol/`: runner protokolünün istemcisi.
- `crates/openrunner/`: `openrunner` binary'si.
- `docs/protocol.tr.md`: self-hosted runner ile github.com arasındaki protokol. Her bilginin kaynağı ve kaydedilmiş trafiği yanında verilir.
- `tests/fixtures/protocol/`: GitHub ile iki runner istemcisi arasında kaydedilmiş protokol trafiği. Her istek ve cevabı için bir JSON dosyası vardır. Secret'lar, hesap adları ve ID'ler sahte değerlerle değiştirilmiştir.
- `tools/capture/`: kaydedilmiş trafiği temizleyip bu fixture'lara çeviren ve kaydedilmiş hiçbir değerin herkese açık bir dosyaya girmediğini kontrol eden araçlar. Ayrıntılar için [tools/capture/README.md](tools/capture/README.md) dosyasına bakın.

## Build

Rust toolchain'i `rust-toolchain.toml` dosyasında sabitlenmiştir.

- `make check`: biçim kontrolü, clippy, testler, cyclomatic complexity sınırı ve capture araçlarının kontrolleri. `lizard`, `uv` ve `pyright` komutları kurulu olmalıdır.
- `make musl`: x64 ve arm64 Linux için statik release binary'leri. `cargo-zigbuild` ve `tools/icu/build.sh` içindeki `zig_pin` değerinin adlandırdığı zig sürümü gerekir. Bu zig, Python `ziglang` paketiyle kurulur: `uv tool install ziglang==<zig_pin>`. Başka bir zig derlemeyi durdurur, çünkü yeni zig sürümlerinin musl hedeflerine verdiği malloc boşaltılan belleği geri kullanmaz ve runner'ın belleği her job'da büyür. Paketi taşıyan başka bir python'u `ZIG_PYTHON` ile verebilirsiniz.

## Lisans

OpenRunner şu iki lisanstan biriyle lisanslanmıştır, seçim sizindir:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

Aksini açıkça belirtmediğiniz sürece, bu projeye eklenmek üzere gönderdiğiniz her katkı, Apache-2.0 lisansındaki tanıma göre, ek bir koşul olmadan yukarıdaki iki lisansla lisanslanır.
