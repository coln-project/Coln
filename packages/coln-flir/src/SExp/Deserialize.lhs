%if False
\begin{code}
module SExp.Deserialize where

import Control.Monad (ap, unless)
import Data.ByteString (ByteString)
import Data.Functor (void)
import Data.Text (Text)
import Data.Vector qualified as V
import Diagnostician
import Prettyprinter

import SExp.Datum
import SExp.Printer ()
\end{code}
%endif

Deserialization is the partial inverse of serialization: it turns data back into FLIR data structures, reporting diagnostics on data that do not correspond to any FLIR data structure. We omit its implementation from the specification, because it is fully specified by the requirement that |deser (ser x)| succeeds and gives back |x|, and that whenever |deser d| succeeds with |x|, |ser x| is |d| (up to source locations).

%if False
\begin{code}
-- Diagnostic codes
--------------------------------------------------------------------------------

data DeserCode
  = -- | A datum has the wrong shape (e.g. a keyword where a list was expected)
    UnexpectedDatum
  | -- | A keyword is not one of the keywords allowed in its position
    UnexpectedKeyword
  | -- | A list has the wrong number of elements
    WrongLength
  | -- | A variable is not bound in the enclosing context
    UnboundVariable
  | -- | A variable refers to more than one binding in the enclosing context
    AmbiguousVariable
  deriving (Eq, Ord, Show, Enum, Bounded)

instance Code DeserCode where
  codeMeta c = CodeMeta (fromEnum c) SError Nothing

-- The deserialization monad
--------------------------------------------------------------------------------

type Diags = [Diagnostic DeserCode] -> [Diagnostic DeserCode]

data DeserCtx l = DeserCtx
  { locate :: l -> Maybe SourceLoc
  -- ^ How to turn the location annotations on data into source locations
  , here :: Maybe l
  -- ^ The location of the innermost enclosing datum, used for errors that
  -- are not about a single datum (e.g. a list being too short)
  }

{- | A deserializer for data with locations of type @l@. Failure is
accompanied by at least one diagnostic. Bind short-circuits on failure; use
'collect' to deserialize independent pieces so that errors in all of them are
reported.
-}
newtype Deser l a = Deser (DeserCtx l -> (Diags, Maybe a))

unDeser :: Deser l a -> DeserCtx l -> (Diags, Maybe a)
unDeser (Deser m) = m

instance Functor (Deser l) where
  fmap f (Deser m) = Deser \c -> fmap (fmap f) (m c)

instance Applicative (Deser l) where
  pure x = Deser \_ -> (id, Just x)
  (<*>) = ap

instance Monad (Deser l) where
  Deser m >>= k = Deser \c -> case m c of
    (w, Nothing) -> (w, Nothing)
    (w, Just x) -> do
      let (w', r) = unDeser (k x) c
      (w . w', r)

-- | Run all the deserializers, reporting the errors of all that fail.
collect :: [Deser l a] -> Deser l [a]
collect ms = Deser \c -> do
  let rs = fmap (`unDeser` c) ms
  (foldr ((.) . fst) id rs, traverse snd rs)

-- | Run a deserializer, returning all diagnostics and the result if successful.
runDeser :: (l -> Maybe SourceLoc) -> Deser l a -> ([Diagnostic DeserCode], Maybe a)
runDeser loc (Deser m) = do
  let (w, r) = m (DeserCtx loc Nothing)
  (w [], r)

-- | Run a deserializer, sending diagnostics to a reporter.
deserializeWith :: Reporter DeserCode -> (l -> Maybe SourceLoc) -> Deser l a -> IO (Maybe a)
deserializeWith r loc m = do
  let (ds, x) = runDeser loc m
  mapM_ (reportTo r) ds
  pure x

-- | For data without source locations. For data read by "SExp.Reader", use
-- 'SExp.Reader.spanLocator'.
noLocation :: l -> Maybe SourceLoc
noLocation = const Nothing

-- Primitive operations
--------------------------------------------------------------------------------

loc :: Datum l -> l
loc = \case
  DSimple _ l -> l
  DCompound _ l -> l

-- | Fail with a diagnostic at the given location, or the ambient location.
failAt :: Maybe l -> DeserCode -> DDoc -> Deser l a
failAt ml c msg = Deser \ctx -> do
  let n = case ml of
        Just l -> ctx.locate l
        Nothing -> ctx.here >>= ctx.locate
      d = Diagnostic c msg [Note (Just sl) Nothing | Just sl <- [n]]
  ((d :), Nothing)

-- | Set the ambient location to that of the given datum.
within :: Datum l -> Deser l a -> Deser l a
within d (Deser m) = Deser \ctx -> m ctx{here = Just (loc d)}

describe :: Datum l -> DDoc
describe = \case
  DSimple s _ -> "`" <> pretty s <> "`"
  DCompound xs _ -> case length xs of
    1 -> "a list of 1 element"
    n -> "a list of" <+> pretty n <+> "elements"

unexpected :: DDoc -> Datum l -> Deser l a
unexpected what d =
  failAt (Just (loc d)) UnexpectedDatum ("expected" <+> what <> ", found" <+> describe d)

wrongLength :: Maybe l -> DDoc -> Int -> Data l -> Deser l a
wrongLength l what n xs =
  failAt l WrongLength $
    "expected" <+> pretty n <+> what <> ", found" <+> pretty (length xs)

-- Combinators
--------------------------------------------------------------------------------

compound :: Datum l -> Deser l (Data l)
compound = \case
  DCompound xs _ -> pure xs
  d -> unexpected "a list" d

-- | A compound of exactly @n@ elements
compoundN :: Int -> Datum l -> Deser l (Data l)
compoundN n d = do
  xs <- compound d
  exactly (Just (loc d)) "elements in the list" n xs

-- | Check that a list of data has exactly @n@ elements.
exactly :: Maybe l -> DDoc -> Int -> Data l -> Deser l (Data l)
exactly l what n xs = do
  unless (length xs == n) $ wrongLength l what n xs
  pure xs

tuple2 :: Datum l -> Deser l (Datum l, Datum l)
tuple2 d =
  compoundN 2 d >>= \case
    [x, y] -> pure (x, y)
    _ -> error "unreachable"

tuple3 :: Datum l -> Deser l (Datum l, Datum l, Datum l)
tuple3 d =
  compoundN 3 d >>= \case
    [x, y, z] -> pure (x, y, z)
    _ -> error "unreachable"

simpleDatum :: Datum l -> Deser l SimpleDatum
simpleDatum = \case
  DSimple s _ -> pure s
  d -> unexpected "a simple datum" d

int :: Datum l -> Deser l Int
int = \case
  DSimple (DInt i) _ -> pure i
  d -> unexpected "an integer" d

string :: Datum l -> Deser l Text
string = \case
  DSimple (DString t) _ -> pure t
  d -> unexpected "a string" d

var :: Datum l -> Deser l Text
var = \case
  DSimple (DVar t) _ -> pure t
  d -> unexpected "a variable" d

symbol :: Datum l -> Deser l Symbol
symbol = \case
  DSimple (DSymbol s) _ -> pure s
  d -> unexpected "a symbol" d

keyword :: Datum l -> Deser l Text
keyword = \case
  DSimple (DKeyword t) _ -> pure t
  d -> unexpected "a keyword" d

hash :: Datum l -> Deser l ByteString
hash = \case
  DSimple (DHash h) _ -> pure h
  d -> unexpected "a hash" d

-- | Dispatch on a keyword, given the allowed keywords.
keywordCases :: Datum l -> [(Text, Deser l a)] -> Deser l a
keywordCases d cases = do
  k <- keyword d
  case lookup k cases of
    Just m -> m
    Nothing -> badKeyword d k (fst <$> cases)

badKeyword :: Datum l -> Text -> [Text] -> Deser l a
badKeyword d k allowed =
  failAt (Just (loc d)) UnexpectedKeyword $
    "expected"
      <+> alternatives
      <> ", found"
      <+> "`" <> pretty (DKeyword k) <> "`"
 where
  quoted k' = "`" <> pretty (DKeyword k') <> "`"
  alternatives = case allowed of
    [k'] -> quoted k'
    _ -> "one of" <+> hsep (punctuate "," (quoted <$> allowed))

{- | A compound starting with a keyword, of the form @(k args...)@. Dispatches
on the keyword; the body is passed the arguments, and is run with the ambient
location set to the compound.
-}
headedCases :: Datum l -> [(Text, Data l -> Deser l a)] -> Deser l a
headedCases d cases = do
  xs <- compound d
  case xs of
    [] -> unexpected "a list starting with a keyword" d
    k : args -> keywordCases k [(name, within d (m args)) | (name, m) <- cases]

-- | Like 'headedCases', but for exactly one allowed keyword
headed :: Text -> Datum l -> (Data l -> Deser l a) -> Deser l a
headed k d m = headedCases d [(k, m)]

-- Classes
--------------------------------------------------------------------------------

class Deserialize a where
  deser :: Datum l -> Deser l a

class DeserializeMany a where
  deserMany :: Data l -> Deser l a

class DeserializeInEnv a where
  deserIn :: Env -> Datum l -> Deser l a

instance Deserialize (Datum ()) where
  deser = pure . void

instance (Deserialize a) => Deserialize [a] where
  deser d = compound d >>= collect . fmap deser

instance (Deserialize a, Deserialize b) => Deserialize (a, b) where
  deser d = do
    (x, y) <- tuple2 d
    (,) <$> deser x <*> deser y

instance (Deserialize a, Deserialize b, Deserialize c) => Deserialize (a, b, c) where
  deser d = do
    (x, y, z) <- tuple3 d
    (,,) <$> deser x <*> deser y <*> deser z

instance Deserialize SimpleDatum where
  deser = simpleDatum

instance Deserialize Int where
  deser = int

instance Deserialize Symbol where
  deser = symbol

instance Deserialize ByteString where
  deser = hash

instance DeserializeInEnv Id where
  deserIn e d = do
    x <- var d
    case V.toList (V.elemIndices x e.names) of
      [i] -> pure (Id i)
      [] -> failAt (Just (loc d)) UnboundVariable $ "unbound variable" <+> describe d
      _ -> failAt (Just (loc d)) AmbiguousVariable $
        "variable" <+> describe d <+> "is bound more than once in the context"
\end{code}
%endif
