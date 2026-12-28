class Janus < Formula
  desc "Build one bootable medium that boots machines of several CPU architectures"
  homepage "https://github.com/Mearman/janus"
  version "0.8.0"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.8.0/janus-0.8.0-aarch64-apple-darwin.tar.gz"
      sha256 "437f9fe5a9891cbf79ca413c644165db8ef76288037f258d3160a473aadc88a1"
    end
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.8.0/janus-0.8.0-x86_64-apple-darwin.tar.gz"
      sha256 "faba319b06173a71590cae13c43a2d055bb46e80b49da6badce4678326448a38"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.8.0/janus-0.8.0-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "d3793d632daff33d67b340f75501bd35fa887878124bfc6d9d1425cc76692066"
    end
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.8.0/janus-0.8.0-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "93c05503a667bdb3d58542393c3947a4c2288918238012808e4f46ac916b8035"
    end
  end

  def install
    bin.install "janus"
    bin.install "janus-helper", "janus-gui" if OS.linux?
  end

  test do
    assert_match "janus", shell_output("#{bin}/janus --version 2>&1")
  end
end
