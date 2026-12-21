# Homebrew formula for the Blastfurnace server and command line client.
#
# It lives in the tap github.com/richardnorthcott/homebrew-tap:
#   brew install richardnorthcott/tap/blastfurnace
#   brew services start blastfurnace
#
# This is the template for the public tap. The url and sha256 are
# placeholders until the first release; each release sets url and
# sha256 to that release's source archive.
class Blastfurnace < Formula
  desc "Open protocol and server for team posts, tasks and agents"
  homepage "https://github.com/richardnorthcott/blastfurnace"
  url "https://github.com/richardnorthcott/blastfurnace/archive/refs/tags/v0.9.0.tar.gz"
  sha256 "0000000000000000000000000000000000000000000000000000000000000000"
  license all_of: ["AGPL-3.0-or-later", "GPL-3.0-or-later"]
  head "https://github.com/richardnorthcott/blastfurnace.git", branch: "main"

  depends_on "rust" => :build

  on_linux do
    depends_on "pkgconf" => :build
    depends_on "openssl@3"
  end

  # From the first release that publishes it (see docs/RELEASING.md):
  # resource "web" do
  #   url "https://github.com/richardnorthcott/blastfurnace/releases/download/vX.Y.Z/blastfurnace-web-vX.Y.Z.wasm"
  #   sha256 "…"
  # end

  def install
    system "cargo", "install", *std_cargo_args(path: "crates/blastfurnace-server")
    system "cargo", "install", *std_cargo_args(path: "crates/blastfurnace-cli")
    # The web client's WebAssembly, which the server serves at /web.
    if resources.any? { |r| r.name == "web" }
      resource("web").stage { (pkgshare/"web").install Dir["*.wasm"].first => "blastfurnace.wasm" }
    end
  end

  def caveats
    <<~EOS
      The server keeps its encrypted database and its key (db.key) in
        #{var}/blastfurnace
      Back up db.key somewhere separate: without it the data can't be read.

      A new server has no admin, and nobody becomes one by registering
      first. Until you finish setup it listens on 127.0.0.1:8640 only
      (Tailscale and the network wait) and refuses every registration.
      After `brew services start blastfurnace`, finish setup one of two ways:

      1. With the setup token the server wrote (single use, 24 hours; a
         restart or `blastfurnace-server --data #{var}/blastfurnace setup-token`
         makes a new one):
           BLASTFURNACE_PASSWORD='a long passphrase' blastfurnace register \
             server=http://127.0.0.1:8640 handle=me name="Me" \
             setup_token="$(cat #{var}/blastfurnace/setup-token)"
         In Smithy, paste the token where it asks for an invite.

      2. Or make the admin directly on this Mac:
           BLASTFURNACE_PASSWORD='a long passphrase' blastfurnace-server \
             --data #{var}/blastfurnace admin create --handle me --name "Me"

      The token is also in the log: #{var}/log/blastfurnace.log
      Tailscale and other listeners start by themselves once setup is done.
    EOS
  end

  service do
    run [opt_bin/"blastfurnace-server", "--data", var/"blastfurnace", "serve",
         "--listen", "127.0.0.1:8640", "--name", "Blastfurnace"]
    keep_alive true
    working_dir var/"blastfurnace"
    log_path var/"log/blastfurnace.log"
    error_log_path var/"log/blastfurnace.log"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/blastfurnace-server --version")
    port = free_port
    pid = spawn bin/"blastfurnace-server", "--data", testpath/"data", "serve",
                "--listen", "127.0.0.1:#{port}", "--name", "Test"
    begin
      sleep 3
      output = shell_output("curl -s http://127.0.0.1:#{port}/.well-known/blastfurnace")
      assert_match "\"protocol\":\"blastfurnace\"", output
      # A fresh server waits for setup, with its token in an owner-only file.
      assert_match "\"needed\":true", output
      assert_predicate testpath/"data/setup-token", :exist?
      assert_equal "600", format("%o", File.stat(testpath/"data/setup-token").mode & 0777)
    ensure
      Process.kill("TERM", pid)
      Process.wait(pid)
    end
  end
end
