class Janus < Formula
  desc "Build one bootable medium that boots machines of several CPU architectures"
  homepage "https://github.com/Mearman/janus"
  version "0.6.0"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.6.0/janus-0.6.0-x86_64-apple-darwin.tar.gz"
      sha256 "de6d4bc5add3b255b457e00c64d9ae083c4235190ea3f7f5feaf41035bd0df1b"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.6.0/janus-0.6.0-aarch64-apple-darwin.tar.gz"
      sha256 "c2b378e1e140766076a13a97da0dbdfbfac5bebe0dbec33ac76c1edeeae687a3"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.6.0/janus-0.6.0-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "ee1fda2656ee7fce6854d0bce94bfc39dbf05aa73f72cbbbbf388e5f0d0f6ba1"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.6.0/janus-0.6.0-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "52b4b940724b49ac7ec7d4cc79acf05fd626878ee622dde8e1d844458cc7054b"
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
