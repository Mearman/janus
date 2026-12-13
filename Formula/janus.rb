class Janus < Formula
  desc "Build one bootable medium that boots machines of several CPU architectures"
  homepage "https://github.com/Mearman/janus"
  version "0.3.0"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.3.0/janus-x86_64-apple-darwin.tar.gz"
      sha256 "43f082738d21ec5da1672474f6f631860fc72db0ebb01acd92e04947ef63f505"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.3.0/janus-aarch64-apple-darwin.tar.gz"
      sha256 "c28f6ba3acd6f7a18018c5a05f28d08eef2c3b261cf246f8c0fe75b21b447d81"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.3.0/janus-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "7e812f0463ae46bbd8fcdc6132bc3828fdac4c714390056db1f19e60cb52b973"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.3.0/janus-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "04e0038721464d50f0d6b256378ff08ca9923289b6c60e59c89eb8ca2dbdff9b"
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
