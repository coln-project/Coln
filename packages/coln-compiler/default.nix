{ mkDerivation, aeson, barbies, base, bytestring, coln-flir
, containers, diagnostician, directory, dlist, filepath, flatparse
, fnotation, hashable, keys, lib, mtl, ordered-containers
, prettyprinter, tasty, tasty-expected-failure, tasty-golden
, tasty-hunit, temporary, text, vector, vector-hashtables
}:
mkDerivation {
  pname = "coln-compiler";
  version = "0.1.0.0";
  src = ./.;
  libraryHaskellDepends = [
    aeson barbies base bytestring coln-flir containers diagnostician
    directory dlist filepath flatparse fnotation hashable keys mtl
    ordered-containers prettyprinter text vector vector-hashtables
  ];
  testHaskellDepends = [
    base bytestring coln-flir containers diagnostician directory
    filepath fnotation ordered-containers prettyprinter tasty
    tasty-expected-failure tasty-golden tasty-hunit temporary text
    vector
  ];
  license = "(Apache-2.0 OR MIT)";
}
