class Janus < Formula
  desc "Build one bootable medium that boots machines of several CPU architectures"
  homepage "https://github.com/Mearman/janus"
  version "0.5.0"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.5.0/janus-x86_64-apple-darwin.tar.gz"
      sha256 "4f08b72a4d08c0e7d7fa7633516113c44b197796f7539dd72479f50aeba30e82"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.5.0/janus-aarch64-apple-darwin.tar.gz"
      sha256 "2cf163a246bdab2f913f60be98b9755b105ed19cc09f7e6d10b584d30d002de2"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.5.0/janus-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "d5d9a4b23a7b2acf81e39694be82d02514c9a570817fa406ddd761ac96707a2e"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.5.0/janus-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "1bc2c8f9453270d4c74a101a6be138eca11e1b010feaac1ed6e590587327e82d"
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
