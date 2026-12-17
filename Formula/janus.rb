class Janus < Formula
  desc "Build one bootable medium that boots machines of several CPU architectures"
  homepage "https://github.com/Mearman/janus"
  version "0.7.0"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.7.0/janus-0.7.0-x86_64-apple-darwin.tar.gz"
      sha256 "a1e33eee5993754adb46e03a5e128738c93e85c5d86ce8fb7df8f51e36092a18"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.7.0/janus-0.7.0-aarch64-apple-darwin.tar.gz"
      sha256 "186c6766841f89ec7bbea6019f52d494ea8d9ecbdcf30774f09fb825f9183255"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.7.0/janus-0.7.0-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "e7569997f333e135ae64935f8287d97a4d298be971eba5ce7a745a22d6140efe"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.7.0/janus-0.7.0-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "dfac8dd9c1a11bb1da8e9b689a4fcb758c44353c3e7df590a6fe933d1e75b916"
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
