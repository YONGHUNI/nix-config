{ stdenv, rustc, pkg-config, systemd }:
stdenv.mkDerivation {
  pname = "ipad-hotspotd";
  version = "0.3.0";
  src = ./.;
  nativeBuildInputs = [ rustc pkg-config ];
  buildInputs = [ systemd ];
  buildPhase = ''
    runHook preBuild
    rustc --edition=2021 -C opt-level=2 main.rs -o ipad-hotspotd
    $CC -std=c11 -Wall -Wextra -Werror -O2 p2p-register.c $(pkg-config --cflags --libs libsystemd) -o p2p-register
    runHook postBuild
  '';
  doCheck = true;
  checkPhase = ''
    rustc --edition=2021 --test main.rs -o tests
    ./tests
  '';
  installPhase = ''
    install -Dm755 ipad-hotspotd "$out/bin/ipad-hotspotd"
    install -Dm755 p2p-register "$out/bin/p2p-register"
  '';
}
