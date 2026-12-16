{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
  };

  outputs =
    inputs:
    let
      inherit (inputs.nixpkgs) lib;
    in
    {
      devShells = lib.genAttrs lib.systems.flakeExposed (
        system:
        let
          pkgs = inputs.nixpkgs.legacyPackages.${system};
        in
        {
          default = pkgs.mkShell {
            packages = with pkgs; [
              cargo
              clippy
              rust-analyzer
              rustc
              rustfmt
              tombi

              # The version of jj-lib in Cargo.toml must match this jj, so that jujuba can read the repositories
              # that jj writes.
              jujutsu

              # The reference that the tests of the semantic diff compare its output with.
              difftastic

              # Prepares the query data that lets the `jujuba-store` crate build without a database.
              sqlx-cli
            ];

            # The cc crate passes Apple targets as `arm64-apple-macosx`, and nixpkgs' clang wrapper warns that this
            # differs from its own `arm64-apple-darwin`, although both name the same platform.
            NIX_CC_WRAPPER_SUPPRESS_TARGET_WARNING = 1;
          };
        }
      );
    };
}
