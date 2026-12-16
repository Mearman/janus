class Janus < Formula
  desc "Build one bootable medium that boots machines of several CPU architectures"
  homepage "https://github.com/Mearman/janus"
  version "0.4.0"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.4.0/janus-x86_64-apple-darwin.tar.gz"
      sha256 "26e17315a8a653282704895d8a087afabfcfa8ab5c39bba8ae27349b96aa84f9"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.4.0/janus-aarch64-apple-darwin.tar.gz"
      sha256 "e386a88b3b8c82f1d16b16a59e9e48d8028cbe7952fd3b616f8e55b665330009"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.4.0/janus-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "7f89ca4da1f4278fa853c3cd7c8ff5ea8ed783ed2dc1708251f95f9e96ef414b"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.4.0/janus-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "68ddbfd10e82d46ed9e8eb2ca3d61be04eedf94747ec0b0763b51ec388dbdc55"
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
