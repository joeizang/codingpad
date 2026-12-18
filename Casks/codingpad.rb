cask "codingpad" do
  arch arm: "aarch64", intel: "x64"

  version "0.4.0"
  sha256 arm:   "18bd2fa6f58d75d7cc38f9ee411ec83b02985e31188d5a7032f43f24911e8738",
         intel: "9553ed73799b814b4e31ff20200d0fb316d95bfba85bc8d2543fd145ff98f10b"

  url "https://github.com/joeizang/codingpad/releases/download/v#{version}/CodingPad_#{version}_#{arch}.dmg"
  name "CodingPad"
  desc "Desktop scratchpad for running scripts and inspecting their results"
  homepage "https://github.com/joeizang/codingpad"

  livecheck do
    url :url
    strategy :github_latest
  end

  depends_on :macos

  app "CodingPad.app"

  zap trash: [
    "~/Library/Application Support/io.github.joeizang.codingpad",
    "~/Library/Caches/codingpad",
    "~/Library/Caches/io.github.joeizang.codingpad",
    "~/Library/Preferences/io.github.joeizang.codingpad.plist",
    "~/Library/Saved Application State/io.github.joeizang.codingpad.savedState",
    "~/Library/WebKit/io.github.joeizang.codingpad",
  ]
end
