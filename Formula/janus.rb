class Janus < Formula
  desc "Build one bootable medium that boots machines of several CPU architectures"
  homepage "https://github.com/Mearman/janus"
  version "0.1.0"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.1.0/janus-x86_64-apple-darwin.tar.gz"
      sha256 "aa306d9cc2746da7f6eb658941fbd9d08c7389253b125cf973006ae1fd04f1cd"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.1.0/janus-aarch64-apple-darwin.tar.gz"
      sha256 "911d3d4fe84d821416fba6e3856d00eabe3ee5147300bfb7b8857995968d579c"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/Mearman/janus/releases/download/v0.1.0/janus-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "63cac654b8bd8f84f35c5ad6e1d3cd989c17b8551f205e93118138a2c88339a6"
    end
    on_arm do
      url "https://github.com/Mearman/janus/releases/download/v0.1.0/janus-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "d47039648a54690d1c74791b287a7db42c2c0e21399f12a2067d8e9e815d76ed"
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
