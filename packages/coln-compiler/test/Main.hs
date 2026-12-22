-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT

module Main (main) where

import Coln.Common
import Coln.Core
import Coln.Diagnostics
import Coln.FLIR qualified as FLIR
import Coln.Frontend.Notation
import Coln.Frontend.Parser
import Coln.Top
import Control.Exception (evaluate, finally, onException)
import Control.Monad (forM_)
import Data.ByteString.Lazy qualified as LBS
import Data.ByteString.Lazy.Char8 qualified as LBS8
import Data.Functor (void)
import Data.Functor.Contravariant (contramap)
import Data.List (intersperse, partition, sort)
import Data.Map.Ordered qualified as OMap
import Data.Text qualified as T
import Data.Text.Encoding qualified as T
import Data.Text.IO.Utf8 qualified as T
import Data.Text.Lazy qualified as TL
import Data.Text.Lazy.Encoding qualified as TLE
import FNotation
import Prettyprinter
import Prettyprinter.Render.Text
import SExp.Datum
import SExp.Deserialize
import SExp.Reader qualified as SExp
import System.Directory (createDirectoryIfMissing, doesFileExist, listDirectory, removePathForcibly)
import System.FilePath (replaceExtension, takeBaseName, takeExtension, (</>))
import System.IO
import System.IO.Temp (withSystemTempFile)
import Test.Tasty (DependencyType (AllSucceed), TestTree, defaultMain, dependentTestGroup, testGroup, withResource)
import Test.Tasty.ExpectedFailure (expectFail)
import Test.Tasty.Golden (findByExtension, goldenVsFile, goldenVsString)
import Test.Tasty.HUnit (Assertion, assertBool, assertFailure, testCase, (@?=))
import Prelude hiding (lex, read)

knownCrashingElaboratorTests :: [String]
knownCrashingElaboratorTests = []

knownCrashingTypeScriptTests :: [String]
knownCrashingTypeScriptTests =
  [ "empty-prop-record-function"
  , "prop-record-nested-dependent"
  , "proof-record"
  , "prop-record"
  ]

main :: IO ()
main = defaultMain =<< goldenTests

goldenTests :: IO TestTree
goldenTests = do
  ts <- mapM id [elaboratorTests, typescriptTests]
  return $ testGroup "All tests" ts

render :: DDoc -> LBS.ByteString
render = TLE.encodeUtf8 . renderLazy . layoutPretty defaultLayoutOptions

prettyEntry :: (Name, Definition Global) -> DDoc
prettyEntry (x, (Definition t a _ m attrs)) =
  vsep $
    [ "global entry named" <+> dpretty x
    , "in mode:" <+> dpretty m
    ]
      ++ (["attrs:" <+> vsep (dpretty <$> attrs) | not (null attrs)])
      ++ [ "type:" <+> prtIn (CtxShape 0 BwdNil) a
         , "value:" <+> dprettyWithNames mempty t.stx
         ]

prettyRealm :: Globals -> (Name, Realm) -> DDoc
prettyRealm ge (x, r) = do
  let ir = generateIr (lowerRealm ge r)
  vsep
    [ "realm named" <+> dpretty x
    , ""
    , "```flir"
    , vsep $ fmap pretty $ serMany ir
    , "```"
    ]

prettyDecls :: Globals -> DDoc
prettyDecls ge =
  vsep $
    intersperse "" $
      (prettyEntry <$> OMap.assocs ge.definitions)
        ++ (prettyRealm ge <$> OMap.assocs ge.realms)

loadGlobals :: FilePath -> IO (Globals, Text)
loadGlobals fp = do
  src <- T.readFile fp
  let f = newFile fp src
  withSystemTempFile "reporter-output" $ \path h -> do
    let r = fileReporter h
    ts <- lex lexConfig (contramap LexerCode r) f
    ns <- read readConfig (contramap ReaderCode r) f ts
    ge <- top (DiagnosticEnv r f) ns
    hFlush h
    hClose h
    msgs <- T.readFile path
    pure (ge, msgs)

elaborate :: FilePath -> IO LBS.ByteString
elaborate fp = renderElaborated <$> loadGlobals fp

renderElaborated :: (Globals, Text) -> LBS.ByteString
renderElaborated (ge, msgs) =
  render $
    vsep
      [ "-- elaborated"
      , prettyDecls ge
      , ""
      , "-- messages"
      , pretty $ msgs
      ]

generateTypeScript :: FilePath -> FilePath -> IO ()
generateTypeScript fp outdir = do
  createDirectoryIfMissing True outdir
  (ge, _) <- loadGlobals fp
  let realms = lowerRealms ge
  forM_ (OMap.assocs realms) $ \(x, r) -> do
    let fn = outdir </> mangleToString x <> ".ts"
    T.writeFile fn (generateTs x r)

typescriptFiles :: FilePath -> IO [FilePath]
typescriptFiles directory =
  sort . filter (\path -> takeExtension path `elem` [".json", ".ts"])
    <$> listDirectory directory

elaboratorTests :: IO TestTree
elaboratorTests = do
  colnFiles <- findByExtension [".coln"] "test/golden"
  let (failingFiles, goldenFiles) = partition (isKnownFailure knownCrashingElaboratorTests) colnFiles
  return $
    testGroup
      "Elaborator golden tests"
      [ testGroup "goldens" (elaboratorGoldenTest <$> goldenFiles)
      , testGroup "known failures" (elaboratorFailingTest <$> failingFiles)
      ]

elaboratorGoldenTest :: FilePath -> TestTree
elaboratorGoldenTest colnFile =
  withResource (loadGlobals colnFile) (const $ pure ()) $ \getGlobals -> do
    let getOutput = renderElaborated <$> getGlobals
    testGroup
      name
      [ goldenVsString "output" outputFile getOutput
      , testCase "flir roundtrip" $ do
          (ge, _) <- getGlobals
          forM_ (OMap.assocs ge.realms) $ \(x, r) ->
            flirRoundtrip (show (dpretty x)) (generateIr (lowerRealm ge r))
      , testCase "no unexpected errors" $ do
          output <- getOutput
          case filter (LBS.isPrefixOf "error[") (LBS8.lines output) of
            [] -> pure ()
            err : _ -> fail (colnFile <> ": " <> TL.unpack (TLE.decodeUtf8 err))
      ]
 where
  name = takeBaseName colnFile
  outputFile = replaceExtension colnFile ".output"

{- | Check that printing the FLIR as text, reading it back, and deserializing
gives back the original FLIR.
-}
flirRoundtrip :: String -> FLIR.Module -> Assertion
flirRoundtrip realmName ir = do
  let ds = serMany ir
      src = TL.toStrict (renderLazy (layoutPretty defaultLayoutOptions (vsep (pretty <$> ds))))
      f = newFile realmName src
      ctx = "realm " <> realmName <> ":\n" <> T.unpack src <> "\n"
      reportFailure :: (Code c) => String -> [Diagnostic c] -> Assertion
      reportFailure what diags =
        assertFailure $ ctx <> what <> ":\n" <> TL.unpack (renderLazy (layoutPretty defaultLayoutOptions (vsep (dpretty <$> diags))))
  case SExp.parseData (T.encodeUtf8 src) of
    Left e -> reportFailure "failed to read" [SExp.sexpDiagnostic f e]
    Right parsed -> do
      assertBool (ctx <> "read different data than were printed") (fmap void parsed == ds)
      case runDeser (SExp.spanLocator f) (deserMany parsed) of
        ([], Just ir') -> assertBool (ctx <> "deserialized to a different schema") (ir' == ir)
        (diags, _) -> reportFailure "failed to deserialize" diags

elaboratorFailingTest :: FilePath -> TestTree
elaboratorFailingTest colnFile =
  expectFail $ testCase (takeBaseName colnFile) $ do
    output <- elaborate colnFile
    -- Force the elaboration to actually happen
    _ <- evaluate $ LBS.length output
    pure ()

typescriptTests :: IO TestTree
typescriptTests = do
  colnFiles <- findByExtension [".coln"] "test/golden/basic-ir"
  let (failingFiles, goldenFiles) = partition (isKnownFailure knownCrashingTypeScriptTests) colnFiles
  goldenTestTrees <- mapM typescriptGoldenTest goldenFiles
  return $
    testGroup
      "TypeScript FFI golden tests"
      [ testGroup "goldens" goldenTestTrees
      , testGroup "known failures" (typescriptFailingTest <$> failingFiles)
      ]

typescriptGoldenTest :: FilePath -> IO TestTree
typescriptGoldenTest colnFile = do
  let name = takeBaseName colnFile
      goldenDir = replaceExtension colnFile ".ts.output"
      outputDir = replaceExtension colnFile ".test"

  createDirectoryIfMissing True goldenDir
  expectedFiles <- typescriptFiles goldenDir

  pure $
    withResource
      ( generateTypeScript colnFile outputDir
          `onException` removePathForcibly outputDir
      )
      (\_ -> removePathForcibly outputDir)
      ( \_ ->
          dependentTestGroup
            name
            AllSucceed
            [ missingGoldenFilesTest goldenDir outputDir expectedFiles
            , testGroup
                "goldens"
                [ goldenVsFile
                    path
                    (goldenDir </> path)
                    (outputDir </> path)
                    (pure ()) -- File already generated
                | path <- expectedFiles
                ]
            ]
      )

typescriptFailingTest :: FilePath -> TestTree
typescriptFailingTest colnFile =
  expectFail $
    testCase (takeBaseName colnFile) $
      generateTypeScript colnFile outputDir `finally` removePathForcibly outputDir
 where
  outputDir = replaceExtension colnFile ".test"

isKnownFailure :: [String] -> FilePath -> Bool
isKnownFailure knownFailures = (`elem` knownFailures) . takeBaseName

missingGoldenFilesTest :: FilePath -> FilePath -> [FilePath] -> TestTree
missingGoldenFilesTest goldenDir outputDir expectedFiles =
  testCase "generated files have goldens" $ do
    actualFiles <- typescriptFiles outputDir
    mapM_ (touchMissingGolden goldenDir) actualFiles
    actualFiles @?= expectedFiles

touchMissingGolden :: FilePath -> FilePath -> IO ()
touchMissingGolden goldenDir path = do
  let goldenFile = goldenDir </> path
  exists <- doesFileExist goldenFile
  if exists then pure () else LBS.writeFile goldenFile mempty
