class Janus < Formula
  desc "Build one bootable medium that boots machines of several CPU architectures"
  homepage "https://github.com/Mearman/janus"
  version "0.2.0"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.2.0/janus-x86_64-apple-darwin.tar.gz"
      sha256 "5dc24d9193728210407038e2c108e0bd781aa3aa13a77e0f6ae7206433566007"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.2.0/janus-aarch64-apple-darwin.tar.gz"
      sha256 "b96ab8a15fce1604d1edcf8b64030ff06d254401cc084be894f4ee2b58a35dec"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.2.0/janus-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "1b151559b717731310ffb82ecd52c17cf3b22ce1e34eabcafe018919fc3df6ab"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.2.0/janus-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "1782d2b5b68206551d260619601d0458c0d1065ca17bb8a57a51052258b48ccc"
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
