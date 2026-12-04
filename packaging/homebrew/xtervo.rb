# typed: false
# frozen_string_literal: true

# Homebrew formula for the xtervo binary release (Linux x86_64).
#
# Bump for a new release:
#   1. update the version in `url` (and the tarball name)
#   2. set sha256 to the value published in the release's SHA256SUMS
#   3. `brew audit --strict --online xtervo` and `brew test xtervo`
#   4. push to the tap (e.g. HeyTycho/homebrew-xtervo)
class Xtervo < Formula
  desc "Native terminal emulator written in Rust and Slint"
  homepage "https://github.com/HeyTycho/xtervo"
  url "https://github.com/HeyTycho/xtervo/releases/download/v0.6.1/xtervo-0.6.1-linux-x86_64.tar.gz"
  sha256 "ebd589ea705c14a13bb32ed7a8f14223042eeb47eb35b4797b612a01db895707"
  license "GPL-3.0-only"

  # The published artifact is a Linux x86_64 ELF binary.
  depends_on :linux
  depends_on arch: :x86_64

  # Runtime libraries: libxkbcommon carries the x11 module (libxkbcommon-x11
  # is not a separate Homebrew formula).  libGL is dlopen()ed for the GPU
  # renderer; xtervo falls back to software rendering when it is unavailable.
  depends_on "fontconfig"
  depends_on "freetype"
  depends_on "libx11"
  depends_on "libxcb"
  depends_on "libxkbcommon"
  depends_on "libxcursor"
  depends_on "libxi"
  depends_on "libxrandr"

  livecheck do
    url :stable
    strategy :github_latest
  end

  def install
    bin.install "xtervo"

    # Make the desktop entry work when the GUI session did not inherit the
    # Homebrew bin directory in PATH; Exec/TryExec must be absolute.
    inreplace "share/applications/xtervo.desktop" do |s|
      s.gsub!("Exec=xtervo", "Exec=#{opt_bin}/xtervo")
      s.gsub!("TryExec=xtervo", "TryExec=#{opt_bin}/xtervo")
    end
    (share/"applications").install "share/applications/xtervo.desktop"

    (share/"icons/hicolor/512x512/apps").install "share/icons/hicolor/512x512/apps/xtervo.png"
    (share/"icons/hicolor/64x64/apps").install "share/icons/hicolor/64x64/apps/xtervo.png"

    pkgshare.install "LICENSE", "README.md", "THIRD_PARTY_NOTICES.md", "LICENSING.md", "BUILD-INFO"
  end

  def caveats
    <<~EOS
      xtervo links against libudev.so.1, which is normally provided by systemd.
      GPU rendering uses the system OpenGL driver; xtervo falls back to
      software rendering when OpenGL is unavailable.
    EOS
  end

  test do
    assert_predicate bin/"xtervo", :executable?
    assert_match "xtervo #{version}", shell_output("#{bin}/xtervo --version")
  end
end
