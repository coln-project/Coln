-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT

module Main (main) where

import Coln.FLIR
import Data.ByteString qualified as BS
import Data.ByteString.Lazy qualified as LBS
import Data.Function (on)
import Data.Functor (void)
import Data.IORef (newIORef, readIORef)
import Data.List (nubBy)
import Data.Text (Text)
import Data.Text qualified as T
import Data.Text.Encoding (encodeUtf8)
import Diagnostician
import FlatParse.Basic qualified as FP
import Prettyprinter (
  Doc,
  LayoutOptions (..),
  PageWidth (..),
  SimpleDocStream,
  defaultLayoutOptions,
  layoutCompact,
  layoutPretty,
  pretty,
  vsep,
 )
import Prettyprinter.Render.Text (renderStrict)
import SExp.Datum
import SExp.Deserialize
import SExp.Printer ()
import SExp.Reader
import Test.QuickCheck.Gen (unGen)
import Test.QuickCheck.Random (mkQCGen)
import Test.Tasty
import Test.Tasty.Golden (goldenVsString)
import Test.Tasty.HUnit
import Test.Tasty.QuickCheck

main :: IO ()
main =
  defaultMain $
    testGroup
      "coln-flir"
      [ testGroup
          "deser . ser = Just"
          [ testProperty "ValType" $ roundtrip @ValType
          , testProperty "Binding" $ roundtrip @Binding
          , testProperty "PrimLiteral" $ roundtrip @PrimLiteral
          , testProperty "TableVariant" $ roundtrip @TableVariant
          , testProperty "LawVariant" $ roundtrip @LawVariant
          , testProperty "Term" $ forAllShrink genScoped shrinkScoped \(Scoped bs t) ->
              roundtripIn bs (t :: Term)
          , testProperty "Conjunction" $ forAllShrink genScoped shrinkScoped \(Scoped bs p) ->
              roundtripIn bs (p :: Conjunction)
          , testProperty "Atom" $ forAllShrink genScoped shrinkScoped \(Scoped bs a) ->
              roundtripIn bs (a :: Atom)
          , testProperty "TableSpec" $ roundtripMany @TableSpec
          , testProperty "Rule" $ roundtripMany @Rule
          , testProperty "Law" $ roundtripMany @Law
          , testProperty "Module" $ roundtripMany @Module
          , testProperty "Query" $ roundtripMany @Module
          ]
      , localOption (QuickCheckTests 2000) $
          testGroup
            "ser . deser = Just, on mutated data"
            [ testProperty "Module" $
                forAll (arbitrary @Module >>= mutateMany . serMany) \ds ->
                  canonical (deserMany ds :: Deser () Module) serMany ds
            , testProperty "Binding" $
                forAll (arbitrary @Binding >>= mutate . ser) \d ->
                  canonical (deser d :: Deser () Binding) ser d
            , testProperty "TableVariant" $
                forAll (arbitrary @TableVariant >>= mutate . ser) \d ->
                  canonical (deser d :: Deser () TableVariant) ser d
            , testProperty "Conjunction" $
                forAll genScoped \(Scoped bs (p :: Conjunction)) -> do
                  let e = bindingsToEnv bs
                  forAll (mutate (serIn e p)) \d ->
                    canonical (deserIn e d :: Deser () Conjunction) (serIn e) d
            ]
      , testGroup
          "reader"
          [ localOption (QuickCheckTests 1000) $ testProperty "read . print = id" \(Layout w) ds ->
              let src = printData w ds
               in counterexample (T.unpack src) $
                    stripped (parseText src) === Right ds
          , localOption (QuickCheckTests 1000) $ testProperty "spans slice out their datum" \(Layout w) ds -> do
              let src = printData w ds
                  f = newFile "test" src
                  bytes = encodeUtf8 src
              counterexample (T.unpack src) case parseBytes bytes of
                Left e -> counterexample (show e) False
                Right parsed ->
                  conjoin
                    [ counterexample (show (sl.span.start, sl.span.end)) $
                        stripped (parseBytes (slice bytes sl)) === Right [void d]
                    | d <- concatMap subdata parsed
                    , Just sl <- [spanLocator f (loc d)]
                    ]
          , testProperty "Module through text" \(Layout w) (mod :: Module) -> do
              let src = printData w (serMany mod)
                  f = newFile "test" src
              counterexample (T.unpack src) case parseText src of
                Left e -> counterexample (show e) False
                Right ds -> case runDeser (spanLocator f) (deserMany ds) of
                  ([], Just mod') -> mod' === mod
                  (diags, _) -> counterexample (render diags) False
          , testCase "extreme integers" do
              parseText "-9223372036854775808 9223372036854775807 -0"
                `assertReads` [DInt minBound, DInt maxBound, DInt 0]
          , testCase "words and escapes" do
              parseText "abc %a.b-c/1 'x `` `a\\`b` \"\\\"\\u0001\\n\" #AAE= #"
                `assertReads` [ DKeyword "abc"
                              , DVar "a.b-c/1"
                              , DSymbol (Symbol "x")
                              , DKeyword ""
                              , DKeyword "a`b"
                              , DString "\"\x01\n"
                              , DHash (BS.pack [0, 1])
                              , DHash ""
                              ]
          , testCase "whitespace around parentheses" do
              stripped (parseText " ( a\r\n( ) ) ")
                @?= Right [compound_ [kw "a", compound_ []]]
          , testGroup
              "errors"
              [ readError "(a (b)" UnclosedParen (0, 1)
              , readError "a)" UnmatchedCloseParen (1, 2)
              , readError "\"abc" UnclosedQuote (0, 1)
              , readError "%`ab" UnclosedQuote (1, 2)
              , readError "\"a\\qb\"" InvalidEscape (2, 4)
              , readError "\"\\ud800\"" InvalidEscape (1, 7)
              , readError "\"\\u12\"" InvalidEscape (1, 5)
              , readError "\"a\nb\"" UnexpectedCharacter (2, 3)
              , readError "99999999999999999999" IntOutOfRange (0, 20)
              , readError "-99999999999999999999" IntOutOfRange (0, 21)
              , readError "#a" InvalidHash (1, 2)
              , readError "1abc" UnexpectedCharacter (1, 2)
              , readError "abc\"x\"" UnexpectedCharacter (3, 4)
              , readError "(%)" UnexpectedCharacter (2, 3)
              , readError "'" UnexpectedCharacter (1, 1)
              , readError "-" UnexpectedCharacter (1, 1)
              , readError "a [" UnexpectedCharacter (2, 3)
              ]
          , testCase "readData reports via the reporter" do
              ref <- newIORef []
              r <- readData (pureReporter ref) (newFile "test" "(a")
              assertBool "should fail" (null r)
              diags <- readIORef ref
              fmap (.code) diags @?= [UnclosedParen]
          ]
      , testGroup
          "corpus (read by the coln-flir-rs-next tests)"
          [ goldenVsString "module" "test/golden/corpus-module.flir" $
              pure $
                corpusFile $
                  serMany moduleCorpus
          , goldenVsString "data" "test/golden/corpus-data.sexp" $
              pure $
                corpusFile dataCorpus
          , goldenVsString "queries" "test/golden/corpus-queries.flir" $
              pure $
                corpusFile $
                  ser <$> queryCorpus
          , testCase "module corpus roundtrips" $
              case runDeser noLocation (deserMany (serMany moduleCorpus)) of
                ([], Just s) -> s == moduleCorpus @? "different module"
                (diags, _) -> assertFailure (render diags)
          , testCase "query corpus roundtrips" $
              case runDeser noLocation (traverse deser (ser <$> queryCorpus)) of
                ([], Just s) -> s == queryCorpus @? "different queries"
                (diags, _) -> assertFailure (render diags)
          ]
      , testGroup
          "diagnostics"
          [ testCase "unbound variable" $
              expectError UnboundVariable 8 (deserMany @Rule) $
                located
                  [ compoundL [compoundL [varL "x", symL "A"]]
                  , compoundL [kwL "and"]
                  , compoundL [symL "B", varL "y"]
                  ]
          , testCase "ambiguous variable" $
              expectError AmbiguousVariable 11 (deserMany @Rule) $
                located
                  [ compoundL [compoundL [varL "x", symL "A"], compoundL [varL "x", symL "A"]]
                  , compoundL [kwL "and"]
                  , compoundL [symL "B", varL "x"]
                  ]
          , testCase "unexpected keyword" $
              expectError UnexpectedKeyword 0 (deserMany @Law) $
                located [kwL "sometimes", compoundL [], compoundL [kwL "and"], compoundL [kwL "and"]]
          , testCase "wrong length is reported at enclosing datum" $
              expectError WrongLength 0 (deser @PrimaryKey) $
                located1 (compoundL [kwL "primarykey", intL 1, intL 2])
          , testCase "errors in independent declarations are all reported" $ do
              let decl x = compoundL [kwL "table", symL x, kwL "bogus", compoundL []]
                  (diags, r) = runDeser testLocator (deserMany @Module (located [decl "a", decl "b"]))
              assertBool "should fail" (null r)
              length diags @?= 2
          ]
      ]

--------------------------------------------------------------------------------
-- Properties

render :: (Code c) => [Diagnostic c] -> String
render = T.unpack . renderStrict . layoutPretty defaultLayoutOptions . vsep . fmap dpretty

datumString :: Datum () -> String
datumString = show . pretty

checkDeser :: (Eq a, Show a) => a -> Deser () a -> Property
checkDeser x m = case runDeser noLocation m of
  ([], Just y) -> y === x
  (ds, _) -> counterexample (render ds) False

roundtrip :: forall a. (Eq a, Show a, Serialize a, Deserialize a) => a -> Property
roundtrip x = counterexample (datumString (ser x)) $ checkDeser x (deser (ser x))

roundtripMany :: forall a. (Eq a, Show a, SerializeMany a, DeserializeMany a) => a -> Property
roundtripMany x =
  counterexample (unlines (datumString <$> serMany x)) $ checkDeser x (deserMany (serMany x))

roundtripIn :: (Eq a, Show a, SerializeInEnv a, DeserializeInEnv a) => Bindings -> a -> Property
roundtripIn bs x = do
  let e = bindingsToEnv bs
  counterexample (datumString (serIn e x)) $ checkDeser x (deserIn e (serIn e x))

{- | If deserialization succeeds, then serializing gives back the input, and it
reports no diagnostics; if it fails, it reports at least one diagnostic.
-}
canonical :: (Eq d, Show d) => Deser () a -> (a -> d) -> d -> Property
canonical m s d = case runDeser noLocation m of
  ([], Just x) -> label "deserialized" $ s x === d
  (ds, Just _) -> counterexample ("succeeded with diagnostics:\n" <> render ds) False
  ([], Nothing) -> counterexample "failed with no diagnostics" False
  (_, Nothing) -> label "rejected" $ property True

--------------------------------------------------------------------------------
-- Corpus

{- | Deterministically generated random FLIR, checked in as golden files so that
the Rust implementation (coln-flir-rs-next) can check that it reads and prints it
identically. Regenerate with @cabal test coln-flir --test-options=--accept@.
-}
moduleCorpus :: Module
moduleCorpus =
  Module $ concatMap (.declarations) $ unGen (vectorOf 60 (arbitrary @Module)) (mkQCGen 2026) 20

dataCorpus :: Data ()
dataCorpus = unGen (vectorOf 300 arbitrary) (mkQCGen 2027) 30

queryCorpus :: [Query]
queryCorpus = unGen (vectorOf 60 (arbitrary @Query)) (mkQCGen 2028) 20

corpusFile :: Data () -> LBS.ByteString
corpusFile ds = LBS.fromStrict (encodeUtf8 (printData (Just 80) ds <> "\n"))

--------------------------------------------------------------------------------
-- Reader

-- | A page width to print with; 'Nothing' means 'layoutCompact'.
newtype Layout = Layout (Maybe Int)
  deriving (Show)

instance Arbitrary Layout where
  arbitrary = Layout <$> oneof [pure Nothing, Just <$> chooseInt (1, 120)]

layout :: Maybe Int -> Doc () -> SimpleDocStream ()
layout = \case
  Nothing -> layoutCompact
  Just w -> layoutPretty (LayoutOptions (AvailablePerLine w 1.0))

printData :: Maybe Int -> Data () -> Text
printData w ds = renderStrict (layout w (vsep (pretty <$> ds)))

parseText :: Text -> Either SExpError (Data FP.Span)
parseText = parseBytes . encodeUtf8

parseBytes :: BS.ByteString -> Either SExpError (Data FP.Span)
parseBytes = parseData

slice :: BS.ByteString -> SourceLoc -> BS.ByteString
slice bytes sl = BS.take (sl.span.end - sl.span.start) $ BS.drop sl.span.start bytes

stripped :: Either e (Data l) -> Either e (Data ())
stripped = fmap (fmap void)

subdata :: Datum l -> [Datum l]
subdata d =
  d : case d of
    DCompound xs _ -> concatMap subdata xs
    DSimple _ _ -> []

assertReads :: Either SExpError (Data FP.Span) -> [SimpleDatum] -> Assertion
assertReads r expected = stripped r @?= Right ((`DSimple` ()) <$> expected)

-- | Check that reading fails with the given error at the given byte offsets.
readError :: Text -> SExpErrorKind -> (Int, Int) -> TestTree
readError src k (s, e) = testCase (show src) case parseText src of
  Right ds -> assertFailure ("expected an error, but read " <> show (fmap void ds))
  Left (SExpError k' sp) -> do
    k' @?= k
    case spanLocator (newFile "test" src) sp of
      Just sl -> (sl.span.start, sl.span.end) @?= (s, e)
      Nothing -> assertFailure "no location"

--------------------------------------------------------------------------------
-- Diagnostic locations

-- | Data located by a unique integer per node, in pre-order.
data L = Leaf (Int -> SimpleDatum) | Node [L]

compoundL :: [L] -> L
compoundL = Node

varL, symL, kwL :: Text -> L
varL t = Leaf (const (DVar t))
symL t = Leaf (const (DSymbol (Symbol t)))
kwL t = Leaf (const (DKeyword t))

intL :: Int -> L
intL i = Leaf (const (DInt i))

located :: [L] -> Data Int
located ls = fst (goMany 0 ls)
 where
  go n = \case
    Leaf f -> (DSimple (f n) n, n + 1)
    Node xs -> do
      let (ds, n') = goMany (n + 1) xs
      (DCompound ds n, n')
  goMany n = \case
    [] -> ([], n)
    x : xs -> do
      let (d, n') = go n x
          (ds, n'') = goMany n' xs
      (d : ds, n'')

located1 :: L -> Datum Int
located1 l = case located [l] of
  [d] -> d
  _ -> error "unreachable"

testFile :: File
testFile = newFile "test" (T.replicate 100 "x")

testLocator :: Int -> Maybe SourceLoc
testLocator i = Just (SourceLoc testFile (Span i i))

{- | Check that deserialization fails with exactly one diagnostic of the given
code, located at the datum with the given pre-order index.
-}
expectError :: DeserCode -> Int -> (d -> Deser Int a) -> d -> Assertion
expectError c i m d = case runDeser testLocator (m d) of
  ([diag], Nothing) -> do
    assertEqual "code" c diag.code
    case diag.notes of
      [Note (Just sl) _] -> assertEqual "location" (i, i) (sl.span.start, sl.span.end)
      _ -> assertFailure "expected a single located note"
  (ds, Nothing) -> assertFailure ("expected one diagnostic, got:\n" <> render ds)
  (_, Just _) -> assertFailure "expected deserialization to fail"

--------------------------------------------------------------------------------
-- Generators

genText :: Gen Text
genText =
  oneof
    [ T.pack <$> listOf1 (elements "abcxyz.-/")
    , T.pack <$> arbitrary
    ]

instance Arbitrary Symbol where
  arbitrary = Symbol <$> genText

instance Arbitrary BS.ByteString where
  arbitrary = BS.pack <$> arbitrary

instance Arbitrary PrimType where
  arbitrary = elements [PrimString, PrimInt]

instance Arbitrary ValType where
  arbitrary = oneof [Prim <$> arbitrary, RowID <$> arbitrary]

instance Arbitrary Binding where
  arbitrary = Binding <$> genText <*> arbitrary

instance Arbitrary PrimLiteral where
  arbitrary = oneof [LitString <$> genText, LitInt <$> arbitrary]

instance Arbitrary PrimaryKey where
  arbitrary = PrimaryKey <$> arbitrary

instance Arbitrary TableVariant where
  arbitrary = oneof [Ground <$> arbitrary, pure View, pure Cons, Union <$> arbitrary]

instance Arbitrary LawVariant where
  arbitrary = elements [Enforced, Monitored]

instance Arbitrary TableSpec where
  -- Columns are never referred to by name, so they may have duplicate names.
  arbitrary = TableSpec <$> arbitrary <*> arbitrary

-- | Bindings with distinct names, so that variables are unambiguous.
genContext :: Gen Bindings
genContext = nubBy ((==) `on` (.name)) <$> arbitrary

class GenIn a where
  genIn :: Int -> Gen a

instance GenIn Term where
  genIn n =
    oneof $
      [Var . Id <$> chooseInt (0, n - 1) | n > 0]
        ++ [LitPrim <$> arbitrary, LitId <$> arbitrary <*> arbitrary]

instance GenIn Atom where
  genIn n = Atom <$> arbitrary <*> liftArbitrary (genIn n) <*> listOf (genIn n)

instance GenIn Equation where
  genIn n = Equation <$> arbitrary <*> genIn n <*> genIn n

instance GenIn Prop where
  genIn n = oneof [Atomic <$> genIn n, Equality <$> genIn n]

instance GenIn Conjunction where
  genIn n = Conjunction <$> scale (`div` 2) (listOf (genIn n))

data Scoped a = Scoped Bindings a
  deriving (Show)

genScoped :: (GenIn a) => Gen (Scoped a)
genScoped = do
  bs <- genContext
  Scoped bs <$> genIn (length bs)

shrinkScoped :: Scoped a -> [Scoped a]
shrinkScoped _ = []

instance Arbitrary Rule where
  arbitrary = do
    bs <- genContext
    Rule bs <$> genIn (length bs) <*> genIn (length bs)

instance Arbitrary Law where
  arbitrary = do
    bs <- genContext
    Law <$> arbitrary <*> pure bs <*> genIn (length bs) <*> genIn (length bs)

instance Arbitrary DeclarationBody where
  arbitrary =
    oneof [DeclareTable <$> arbitrary, DeclareRule <$> arbitrary, DeclareLaw <$> arbitrary]

instance Arbitrary Module where
  arbitrary = Module <$> scale (`div` 3) arbitrary

instance Arbitrary Query where
  arbitrary = do
    ctx <- genContext
    Query ctx <$> genIn (length ctx)

instance Arbitrary SimpleDatum where
  arbitrary =
    oneof
      [ DInt <$> oneof [arbitrary, chooseAny, elements [minBound, maxBound]]
      , DString <$> genText
      , DVar <$> genText
      , DSymbol <$> arbitrary
      , DKeyword <$> genKeyword
      , DHash <$> arbitrary
      ]

-- | Keywords biased towards those that appear in FLIR.
genKeyword :: Gen Text
genKeyword =
  frequency
    [ (4, elements ["string", "int", "ground", "primarykey", "view", "cons", "union", "and", "=", "id", "table", "rule", "law", "enforced", "monitored"])
    , (1, genText)
    ]

instance Arbitrary (Datum ()) where
  arbitrary = sized go
   where
    go n
      | n <= 1 = simple
      | otherwise =
          frequency
            [ (1, simple)
            ,
              ( 2
              , do
                  -- split the size among the children, to keep the tree small
                  k <- chooseInt (0, min 8 n)
                  compound_ <$> vectorOf k (go ((n - 1) `div` max 1 k))
              )
            ]
    simple = (`DSimple` ()) <$> arbitrary

  shrink = \case
    DSimple _ _ -> []
    DCompound xs _ -> xs ++ (compound_ <$> shrinkList shrink xs)

-- | Make a small random change somewhere in a list of data.
mutateMany :: Data () -> Gen (Data ())
mutateMany xs =
  frequency $
    [(1, (: xs) <$> arbitrary)]
      ++ [ (6, do i <- chooseInt (0, length xs - 1); modifyAt i xs)
         | not (null xs)
         ]
 where
  modifyAt i ys = do
    let (before, rest) = splitAt i ys
    (y, rest') <- case rest of
      y : rest' -> pure (y, rest')
      [] -> error "unreachable"
    y' <-
      frequency
        [ (1, pure [])
        , (1, pure [y, y])
        , (1, (: []) <$> arbitrary)
        , (6, (: []) <$> mutate y)
        ]
    pure (before ++ y' ++ rest')

mutate :: Datum () -> Gen (Datum ())
mutate = \case
  DCompound ys _ -> compound_ <$> mutateMany ys
  DSimple _ _ -> arbitrary
