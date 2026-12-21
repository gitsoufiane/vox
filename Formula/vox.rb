class Vox < Formula
  desc "Fast local text-to-speech CLI and daemon for macOS"
  homepage "https://github.com/gitsoufiane/vox"
  url "https://github.com/gitsoufiane/vox/archive/refs/tags/v0.1.1.tar.gz"
  sha256 "7d8f7076ceb5f164c22dd09d55c0e4db5aaeb2881e097255a185d10f1834f644"
  license "MIT"
  head "https://github.com/gitsoufiane/vox.git", branch: "master"

  depends_on "rust" => :build
  depends_on arch: :arm64
  depends_on :macos

  def install
    system "cargo", "install", *std_cargo_args
  end

  def caveats
    <<~EOS
      Then:
        vox install phonon        # or kokoro; downloads the model
        vox daemon install        # keep the model loaded, start at login
        vox skill install         # Pi agent skill
      The hotkeys need Accessibility access for:
        #{opt_bin}/vox
    EOS
  end

  test do
    assert_match "phonon", shell_output("#{bin}/vox models --json")
    assert_match "name: vox", shell_output("#{bin}/vox skill show")
  end
end
