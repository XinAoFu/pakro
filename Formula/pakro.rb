class Pakro < Formula
  desc "Shared language and package management for Python projects"
  homepage "https://github.com/XinAoFu/pakro"
  version "0.1.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/XinAoFu/pakro/releases/download/v0.1.0/pakro-v0.1.0-macos-arm64.tar.gz"
      sha256 "c67bac6b4c9add3b994403199cce3544a26917f2be3a637c2649ef5e4b06c2f5"
    end
  end

  def install
    bin.install "pakro"
  end

  def caveats
    <<~EOS
      To activate Pakro in your shell, add this to ~/.zshrc (or ~/.bashrc):
        eval "$(pakro activate zsh)"
    EOS
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/pakro --version")
  end
end
