cask "openrunner" do
  version "@VERSION@"
  sha256 "@SHA256@"

  url "https://github.com/KilimcininKorOglu/OpenRunner/releases/download/v#{version}/openrunner-darwin-arm64.tar.gz"
  name "OpenRunner"
  desc "Self-hosted runner for GitHub Actions"
  homepage "https://github.com/KilimcininKorOglu/OpenRunner"

  livecheck do
    url :url
    strategy :github_latest
  end

  depends_on arch: :arm64
  depends_on :macos

  installer script: {
    executable: "cask.sh",
    args:       ["install", version.to_s],
  }
  binary "openrunner.sh", target: "openrunner"

  # The script leaves the service alone during an upgrade.
  uninstall script: {
    executable: "cask.sh",
    args:       ["remove"],
  }

  zap trash: [
    "~/.config/openrunner",
    "~/.local/share/openrunner",
    "~/Library/Logs/openrunner",
  ]

  caveats <<~EOS
    The first installation starts the service. It also starts at each login.
    Add a repository or an organization with:
      openrunner configure
  EOS
end
