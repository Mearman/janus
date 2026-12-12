class Janus < Formula
  desc "Build one bootable medium that boots machines of several CPU architectures"
  homepage "https://github.com/Mearman/janus"
  version "0.1.1"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.1.1/janus-x86_64-apple-darwin.tar.gz"
      sha256 "7f1ce2e888fdaacf6a535362eda308590cf336d66541a1ab5c8ca38782e3186f"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.1.1/janus-aarch64-apple-darwin.tar.gz"
      sha256 "0b33255f3689ae1d65ecf5cd8b405e5b2308f68a42a3beff8fee3f782960d2ec"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.1.1/janus-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "6545e9ce0a09e28043eed3fa1b1aade4392de590479f4a1ec6ecfa5d8e013c27"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.1.1/janus-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "3e00afb1f8b31d788b2dd71e141227a38b4b84e067de6a2f2697f2a1b0495fa3"
    end
  end

  def install
    bin.install "janus"
    bin.install "janus-helper" if File.exist?("janus-helper")
    bin.install "janus-gui" if File.exist?("janus-gui")
  end

  test do
    assert_match "janus", shell_output("#{bin}/janus --version")
  end
end
