class Janus < Formula
  desc "Build one bootable medium that boots machines of several CPU architectures"
  homepage "https://github.com/Mearman/janus"
  version "0.1.0"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.1.0/janus-x86_64-apple-darwin.tar.gz"
      sha256 "ec9475b31e0fed0c4748cbfe8e94f9166b5bd98f7bbe5134a5049ec99c7f0e6e"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.1.0/janus-aarch64-apple-darwin.tar.gz"
      sha256 "6e2a8df49ea09691c1705d3bbadcbcad4dc8ab9736014d86e742721e1b002684"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.1.0/janus-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "5690512bb6acad294d6c2f452bdae96fcb51638c7f77b094405c118b4c4d2aa1"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.1.0/janus-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "06e7c667d09a6657745c8d7a0f10b015212937031762a053b1996687f2676cfa"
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
