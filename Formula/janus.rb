class Janus < Formula
  desc "Build one bootable medium that boots machines of several CPU architectures"
  homepage "https://github.com/Mearman/janus"
  version "0.3.1"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.3.1/janus-x86_64-apple-darwin.tar.gz"
      sha256 "b17bee2e4c51285ce0860ca695a14ad5422ac848fc2ea9482e50cc8dd3a10074"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.3.1/janus-aarch64-apple-darwin.tar.gz"
      sha256 "4ee14252e135798fecb4a4fe2e4cf4a0aeb41eba3d2ba3d993a49f23b17d8417"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.3.1/janus-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "a047f43b049648fc8a4f4c623af901fb5889fdbb7f845eaa763fcaf9c6a967e5"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.3.1/janus-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "5f16dad5307aa4342af892e0bc9bfab6bb8ca4c3d1628cf5fcd9475541d1c14f"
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
