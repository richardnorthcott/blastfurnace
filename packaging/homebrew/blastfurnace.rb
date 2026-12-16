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
  url "https://github.com/richardnorthcott/blastfurnace/archive/refs/tags/v0.5.0.tar.gz"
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

      The service listens on 127.0.0.1:8640. Register the first account,
      which becomes the server admin:
        BLASTFURNACE_PASSWORD='a long passphrase' blastfurnace register server=http://127.0.0.1:8640 handle=me name="Me"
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
    ensure
      Process.kill("TERM", pid)
      Process.wait(pid)
    end
  end
end
