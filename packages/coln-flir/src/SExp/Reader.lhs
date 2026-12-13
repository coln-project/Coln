%if False
\begin{code}
{-# LANGUAGE MultiWayIf #-}

module SExp.Reader
  ( -- * Errors
    SExpErrorKind (..)
  , SExpError (..)
  , sexpDiagnostic
  , spanLocator
    -- * Parsers
  , datum
  , data_
    -- * Running the reader
  , parseData
  , readData
  )
where

import Control.Monad (unless, when)
import Data.ByteString (ByteString)
import Data.ByteString.Base64 (decodeBase64Untyped)
import Data.Char (chr, digitToInt, isHexDigit)
import Data.Text (Text)
import Data.Text qualified as T
import Data.Text.Encoding (decodeUtf8, encodeUtf8)
import Data.Text.Unsafe qualified as TU
import Diagnostician qualified as D
import FlatParse.Basic

import SExp.Datum
import SExp.Printer (needsEscape, validWordInner, validWordStart)
\end{code}
%endif

Reading is the verb typically used in lisp to refer to turning text into s-expressions. We omit the implementation of the reader from the specification, because it is fully specified by being a partial inverse (up to whitespace) of the pretty-printer. The curious reader can read the source.

%if False
\begin{code}
-- Errors
--------------------------------------------------------------------------------

data SExpErrorKind
  = -- | A @(@ with no matching @)@
    UnclosedParen
  | -- | A @)@ with no matching @(@
    UnmatchedCloseParen
  | -- | A string or backtick-quoted word with no closing delimiter
    UnclosedQuote
  | -- | A backslash escape that the printer does not produce
    InvalidEscape
  | -- | An integer literal that does not fit in an 'Int'
    IntOutOfRange
  | -- | A hash whose contents are not valid padded base64
    InvalidHash
  | -- | A character that cannot begin (or continue) a datum here
    UnexpectedCharacter
  deriving (Eq, Ord, Show, Enum, Bounded)

instance D.Code SExpErrorKind where
  codeMeta c = D.CodeMeta (fromEnum c) D.SError Nothing

data SExpError = SExpError {kind :: SExpErrorKind, span :: Span}
  deriving (Eq, Show)

{- | Convert a flatparse span into a source location, for data read from the
UTF-8 encoding of the contents of a file.
-}
spanLocator :: D.File -> Span -> Maybe D.SourceLoc
spanLocator f (Span (Pos s) (Pos e)) = do
  -- flatparse positions count bytes from the end of the input
  let n = TU.lengthWord8 f.contents
  Just $ D.SourceLoc f (D.Span (n - s) (n - e))

sexpDiagnostic :: D.File -> SExpError -> D.Diagnostic SExpErrorKind
sexpDiagnostic f (SExpError k s) =
  D.Diagnostic k msg [D.Note (Just sl) Nothing | Just sl <- [spanLocator f s]]
 where
  emptySpan = case s of Span a b -> a == b
  msg = case k of
    UnclosedParen -> "unclosed parenthesis"
    UnmatchedCloseParen -> "unmatched closing parenthesis"
    UnclosedQuote -> "unclosed quotation"
    InvalidEscape -> "invalid escape sequence"
    IntOutOfRange -> "integer literal out of range"
    InvalidHash -> "invalid base64 in hash"
    UnexpectedCharacter
      | emptySpan -> "unexpected end of input"
      | otherwise -> "unexpected character"

type P = Parser SExpError

-- | The span of the next character, or an empty span at end of input
nextCharSpan :: P Span
nextCharSpan =
  lookahead (withSpan anyChar \_ s -> pure s)
    <|> (getPos >>= \p -> pure (Span p p))

failNext :: SExpErrorKind -> P a
failNext k = nextCharSpan >>= err . SExpError k

-- | Run a parser, and get the span of what it consumed
spanned :: P a -> P (a, Span)
spanned p = withSpan p \a s -> pure (a, s)

ascii :: Char -> P ()
ascii c = skipSatisfyAscii (== c)

-- Whitespace and delimiters
--------------------------------------------------------------------------------

isWhitespace :: Char -> Bool
isWhitespace c = c == ' ' || c == '\t' || c == '\n' || c == '\r'

whitespace :: P ()
whitespace = skipMany $ skipSatisfyAscii isWhitespace

-- | Bare atoms must be followed by whitespace, a parenthesis, or end of input.
delimited :: P ()
delimited =
  lookahead (eof <|> skipSatisfyAscii (\c -> isWhitespace c || c == '(' || c == ')'))
    <|> failNext UnexpectedCharacter

-- Quoted text (strings and backtick-quoted words)
--------------------------------------------------------------------------------

-- | Text delimited by @d@, using the escapes produced by 'SExp.Printer.escape'.
quoted :: Char -> P Text
quoted d = do
  ((), open) <- spanned (ascii d)
  go open []
 where
  go open acc = do
    chunk <- byteStringOf $ skipMany $ skipSatisfy (not . needsEscape d)
    let acc' = decodeUtf8 chunk : acc
    branch
      (ascii d)
      (pure $ T.concat $ reverse acc')
      ( branch
          (lookahead (ascii '\\'))
          (escaped >>= \c -> go open (T.singleton c : acc'))
          (branch eof (err (SExpError UnclosedQuote open)) (failNext UnexpectedCharacter))
      )
  escaped = do
    start <- getPos
    ascii '\\'
    let invalid :: P a
        invalid = do
          end <- getPos
          err (SExpError InvalidEscape (Span start end))
    c <- anyChar <|> invalid
    if
      | c == d -> pure d
      | otherwise -> case c of
          '\\' -> pure '\\'
          'n' -> pure '\n'
          'r' -> pure '\r'
          't' -> pure '\t'
          'b' -> pure '\b'
          'f' -> pure '\f'
          'u' -> do
            ds <- traverse (const (satisfyAscii isHexDigit <|> invalid)) [1 :: Int .. 4]
            let n = foldl (\a x -> 16 * a + digitToInt x) 0 ds
            -- surrogate code points cannot be represented in 'Text'
            when (0xD800 <= n && n <= 0xDFFF) invalid
            pure (chr n)
          _ -> invalid

-- Simple data
--------------------------------------------------------------------------------

-- | A word, in the format produced by 'SExp.Printer.wordSafe'
word :: P Text
word =
  quoted '`'
    <|> ( decodeUtf8
            <$> byteStringOf (skipSatisfy validWordStart >> skipMany (skipSatisfy validWordInner))
        )
    <|> failNext UnexpectedCharacter

int :: P Int
int = do
  (i, s) <- spanned do
    neg <- branch (ascii '-') (pure True) (pure False)
    n <- anyAsciiDecimalInteger <|> failNext UnexpectedCharacter
    pure (if neg then negate n else n)
  unless (toInteger (minBound :: Int) <= i && i <= toInteger (maxBound :: Int)) $
    err (SExpError IntOutOfRange s)
  pure (fromInteger i)

isBase64 :: Char -> Bool
isBase64 c =
  ('A' <= c && c <= 'Z')
    || ('a' <= c && c <= 'z')
    || ('0' <= c && c <= '9')
    || c == '+'
    || c == '/'
    || c == '='

hash :: P ByteString
hash = do
  ascii '#'
  (b, s) <- spanned $ byteStringOf $ skipMany $ skipSatisfyAscii isBase64
  case decodeBase64Untyped b of
    Right h -> pure h
    Left _ -> err (SExpError InvalidHash s)

-- | A simple datum, which must be followed by a delimiter
simple :: P SimpleDatum
simple = do
  c <- lookahead anyChar
  d <-
    if
      | c == '"' -> DString <$> quoted '"'
      | c == '%' -> ascii '%' >> DVar <$> word
      | c == '\'' -> ascii '\'' >> DSymbol . Symbol <$> word
      | c == '#' -> DHash <$> hash
      | c == '-' || isDigit c -> DInt <$> int
      | c == '`' || validWordStart c -> DKeyword <$> word
      | otherwise -> failNext UnexpectedCharacter
  delimited
  pure d

-- Compound data
--------------------------------------------------------------------------------

-- | A single datum. Does not skip leading whitespace.
datum :: P (Datum Span)
datum = withSpan datum' \f s -> pure (f s)
 where
  datum' =
    branch
      (lookahead (ascii '('))
      (DCompound <$> compound)
      (branch (lookahead (ascii ')')) (failNext UnmatchedCloseParen) (DSimple <$> simple))

compound :: P (Data Span)
compound = do
  ((), open) <- spanned (ascii '(')
  let go acc = do
        whitespace
        branch
          (ascii ')')
          (pure (reverse acc))
          (branch eof (err (SExpError UnclosedParen open)) (datum >>= go . (: acc)))
  go []

-- | A sequence of data separated by whitespace, up to the end of input
data_ :: P (Data Span)
data_ = go []
 where
  go acc = do
    whitespace
    branch eof (pure (reverse acc)) (datum >>= go . (: acc))

-- Running the reader
--------------------------------------------------------------------------------

parseData :: ByteString -> Either SExpError (Data Span)
parseData b = case runParser data_ b of
  OK ds _ -> Right ds
  Err e -> Left e
  -- 'data_' only fails by throwing an error
  Fail -> error "SExp.Reader.parseData: unexpected failure"

-- | Read the contents of a file, reporting any error.
readData :: D.Reporter SExpErrorKind -> D.File -> IO (Maybe (Data Span))
readData r f = case parseData (encodeUtf8 f.contents) of
  Right ds -> pure (Just ds)
  Left e -> do
    D.reportTo r (sexpDiagnostic f e)
    pure Nothing
\end{code}
%endif
