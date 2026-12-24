class Cowsh < Formula
  desc "Snapshot-restored Copy-on-Write ARM64 Linux microVM engine for Apple Silicon"
  homepage "https://cowsh.suhaib.in"
  version "0.10.3"
  url "https://github.com/suhaibbinyounis/cowsh/releases/download/v0.10.3/cowsh-darwin-arm64.tar.gz"
  sha256 "7f7babeb9c83febd761d474cc4a626be11cc7556f7ff8720b7bf01baf973289a"
  license "Apache-2.0"

  head do
    url "https://github.com/suhaibbinyounis/cowsh.git", branch: "main"
    depends_on "rust" => :build
  end

  depends_on arch: :arm64
  depends_on macos: :sequoia

  def install
    if build.head?
      system "cargo", "install", *std_cargo_args(path: "crates/cowsh-cli")
    else
      bin.install "cowsh"
    end
    libexec.install "entitlements.plist"
    system "/usr/bin/codesign", "--force", "--sign", "-",
           "--entitlements", libexec/"entitlements.plist", bin/"cowsh"
  end

  def caveats
    <<~EOS
      On first run, `cowsh` downloads the pinned ARM64 Linux kernel + BusyBox
      base bundle into ~/.cowsh/kernels/linux-arm64/ and freezes ~/.cowsh/snapshots/default.
      Verify your environment at any time with:
        cowsh doctor
    EOS
  end

  test do
    assert_match "Copy-on-Write Linux microVM", shell_output("#{bin}/cowsh --help")
    ENV["COWSH_HOME"] = testpath.to_s
    assert_match "Hypervisor.framework", shell_output("#{bin}/cowsh doctor")
  end
end
