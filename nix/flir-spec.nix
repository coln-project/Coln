# Builds the FLIR specification (packages/coln-flir/doc/spec.lhs) as a PDF.
# The spec is a literate Haskell document that includes the coln-flir sources,
# so it is preprocessed with lhs2TeX before running LaTeX.
{
  lib,
  stdenvNoCC,
  haskellPackages,
  texliveBasic,
}:

let
  root = ../packages/coln-flir;
  tex = texliveBasic.withPackages (
    ps: with ps; [
      latexmk
      # used by lhs2TeX's poly style
      polytable
      lazylist
      # used by the spec
      amsmath
      caption
      cm-super # T1/TS1 fonts
      oberdiek # centernot
      etoolbox
      footmisc
      koma-script
      listings
      newtx
      stmaryrd
      tools
      xkeyval
      xpatch
    ]
  );
in
stdenvNoCC.mkDerivation {
  name = "flir-spec";

  src = lib.fileset.toSource {
    inherit root;
    fileset = lib.fileset.unions [
      (root + "/doc")
      (root + "/src")
    ];
  };

  nativeBuildInputs = [
    haskellPackages.lhs2tex
    tex
  ];

  buildPhase = ''
    runHook preBuild
    export HOME="$TMPDIR"
    cd doc
    lhs2TeX --poly spec.lhs -o spec.tex
    # doc/.latexmkrc puts the output in doc/build
    latexmk -pdf -interaction=nonstopmode -halt-on-error spec.tex
    runHook postBuild
  '';

  installPhase = ''
    runHook preInstall
    mkdir -p $out
    cp build/spec.pdf $out/flir-spec.pdf
    runHook postInstall
  '';
}
