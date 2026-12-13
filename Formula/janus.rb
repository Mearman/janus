class Janus < Formula
  desc "Build one bootable medium that boots machines of several CPU architectures"
  homepage "https://github.com/Mearman/janus"
  version "0.3.2"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.3.2/janus-x86_64-apple-darwin.tar.gz"
      sha256 "831a9f41028ef94d77ff97fd682e95fa424f2d038c0169146ba86e2492f7f8a9"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.3.2/janus-aarch64-apple-darwin.tar.gz"
      sha256 "2340a588be2b8d8ef55940e779f022f25d222d15e9fde46d37fb9a1a1a6b58e4"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.3.2/janus-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "732a73314b1659a1111652539cb71ead6429af17e1d4faa0d884b972f7f8643f"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.3.2/janus-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "c9fa23be681118f8be2b345a97602988b27921a32e0ec843779f02ff5e3cc9c0"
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
