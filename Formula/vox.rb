class Vox < Formula
  desc "Fast local text-to-speech CLI and daemon for macOS"
  homepage "https://github.com/gitsoufiane/vox"
  url "https://github.com/gitsoufiane/vox/archive/refs/tags/v0.3.1.tar.gz"
  sha256 "c1ea4df1101f432194e76a6aa801dcafe965d36a4b7d56d6a1a39bc768c93303"
  license "GPL-3.0-or-later"
  head "https://github.com/gitsoufiane/vox.git", branch: "master"

  depends_on "rust" => :build
  depends_on arch: :arm64
  depends_on :macos

  # The sherpa-onnx and piper-phonemize build scripts download these without a hash check;
  # pin them here and hand them over through the crates' *_ARCHIVE_DIR variables.
  resource "sherpa-onnx" do
    url "https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.4/sherpa-onnx-v2.0.4-osx-arm64-static-lib.tar.bz2"
    sha256 "9ad41dac6b0dec78a6750a494eb596c9eadce91e0f232bfe1b361b1ced7cd25e"
  end

  resource "piper-phonemize" do
    url "https://github.com/csukuangfj/piper-phonemize/releases/download/v1.6.1/piper-phonemize-v1.6.1-macos-arm64-static-lib.tar.bz2"
    sha256 "8ca4b7ded6edfcfd96362cfe678cbb925ed040268b4af1fbf3e5591bbbc4dcfe"
  end

  def install
    archives = buildpath/"prebuilt"
    archives.mkpath
    # Homebrew already fetched and checked these; the build sandbox cannot fetch again.
    %w[sherpa-onnx piper-phonemize].each do |name|
      r = resource(name)
      cp r.cached_download, archives/File.basename(r.url)
    end
    ENV["SHERPA_ONNX_ARCHIVE_DIR"] = archives
    ENV["PIPER_PHONEMIZE_ARCHIVE_DIR"] = archives
    system "cargo", "install", *std_cargo_args
  end

  def caveats
    <<~EOS
      Then:
        vox install phonon        # downloads the default model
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
