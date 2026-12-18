class Lumos < Formula
  desc "Native Bash 5+ line-editor plugin with ghost autosuggestions, syntax highlighting, and inline fuzzy pickers"
  homepage "https://github.com/christian-deleon/lumos"
  version "0.6.1"
  license "MIT"

  head "https://github.com/christian-deleon/lumos.git", branch: "main"

  on_macos do
    on_arm do
      url "https://github.com/christian-deleon/lumos/releases/download/v#{version}/lumos-#{version}-darwin_aarch64.tar.gz"
      sha256 "fcdc033c9219051cc5cd18ab0f8893be54595cfdddb6dfc84c4f116fcf11e19d"
    end
    on_intel do
      url "https://github.com/christian-deleon/lumos/releases/download/v#{version}/lumos-#{version}-darwin_x86_64.tar.gz"
      sha256 "2b51d2094976b8c7bef636b7a4cb37c1a331e324566c30313fe0f94a5b1ca40a"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/christian-deleon/lumos/releases/download/v#{version}/lumos-#{version}-linux_aarch64.tar.gz"
      sha256 "7ef02e9eec0e9a260ba856ff0f149398ddded5cc137ca11c987e86b35fa5903b"
    end
    on_intel do
      url "https://github.com/christian-deleon/lumos/releases/download/v#{version}/lumos-#{version}-linux_x86_64.tar.gz"
      sha256 "4c3829bb16ef2d3ef1e71e1a4b4071c47bbdac85c7e9f18dc4f0ac655c282ca7"
    end
  end

  depends_on "bash"
  depends_on "rust" => :build if build.head?

  def install
    if build.head?
      system "cargo", "build", "--release", "--locked"
      so = OS.mac? ? "target/release/liblumos.dylib" : "target/release/liblumos.so"
      (lib/"lumos").install so => "lumos.so"
      (share/"lumos").install "share/lumos.bash"
    else
      (lib/"lumos").install "lumos.so"
      (share/"lumos").install "lumos.bash"
    end
  end

  def caveats
    <<~EOS
      Add this line to the end of your ~/.bashrc:
        [[ -f "#{HOMEBREW_PREFIX}/share/lumos/lumos.bash" ]] && source "#{HOMEBREW_PREFIX}/share/lumos/lumos.bash"

      On macOS, make sure you are running Homebrew's Bash 5+ (#{HOMEBREW_PREFIX}/bin/bash),
      not Apple's bundled Bash 3.2 (/bin/bash).
    EOS
  end

  test do
    assert_predicate lib/"lumos/lumos.so", :exist?
    assert_predicate share/"lumos/lumos.bash", :exist?
  end
end
