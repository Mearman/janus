class Janus < Formula
  desc "Build one bootable medium that boots machines of several CPU architectures"
  homepage "https://github.com/Mearman/janus"
  version "0.3.3"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.3.3/janus-x86_64-apple-darwin.tar.gz"
      sha256 "1f1be56ac11b69f8cdeed1a2c71f6ddfdd2006e1b08ac1e530cfa3bd443ca456"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.3.3/janus-aarch64-apple-darwin.tar.gz"
      sha256 "0189e80f10d91c5af778b9b9a065f3a981c12060cc305fc2efc2b00686c729d5"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.3.3/janus-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "e72a43f341c4f9e59668969fb8409232d5c9bc2abaeea9272756efff21ee6c84"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.3.3/janus-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "1496ad9958d9586b8a1a560256c3f6211bc5e319be7d61df251fe85f0e2e44a0"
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
