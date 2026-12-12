\ignore{
\begin{code}
module SExp.Reader where

import Data.Text (Text)
import Data.Char (isLetter)
import Data.Text.Encoding (decodeUtf8)
import Data.ByteString (ByteString)
import Data.ByteString.Base64 (decodeBase64)
import Data.Base64.Types (assertBase64, Alphabet(StdPadded))
import FlatParse.Basic hiding (string)

import SExp.Datum
\end{code}
} 

Reading is the verb typically used in lisp to refer to turning text into s-expressions. We omit the implementation of the reader from the specification, because it is fully specified by being a partial inverse (up to whitespace) of the pretty-printer. The curious reader can read the source.

\ignore{
\begin{code}
data SExpError = UnclosedParen Pos | UnclosedString Pos
  deriving (Show)

int :: Parser SExpError Int
int = anyAsciiDecimalInt

-- TODO: handle escapes
string :: Parser SExpError Text
string = do
  $(char '\"')
  contents <- byteStringOf $ skipMany $ skipSatisfy (/= '\"')
  $(char '\"')
  pure $ decodeUtf8 contents

-- TODO: replace isLetter with more precise predicate
word :: Parser SExpError Text
word = fmap decodeUtf8 $ byteStringOf $ skipSome $ skipSatisfy isLetter

varid :: Parser SExpError Text
varid = $(char '%') >> word

symbol :: Parser SExpError Symbol
symbol = fmap Symbol $ $(char '\'') >> word

isBase64 :: Char -> Bool
isBase64 c =
  ('A' <= c && c <= 'Z') ||
  ('a' <= c && c <= 'z') ||
  ('0' <= c && c <= '9') ||
  c == '+' || c == '/'

hash :: Parser SExpError ByteString
hash = $(char '#') >> (fmap (decodeBase64 . assertBase64 @'StdPadded) $ byteStringOf $ skipMany $ skipSatisfy isBase64)

simple :: Parser SExpError SimpleDatum
simple =
  (DInt <$> int) <|>
  (DString <$> string) <|>
  (DVar <$> varid) <|>
  (DHash <$> hash) <|>
  (DSymbol <$> symbol) <|>
  (DKeyword <$> word)

compound :: Parser SExpError [Datum Span]
compound = do
  $(char '(')
  exprs <- many sexp
  $(char ')')
  pure exprs

whitespace :: Parser e ()
whitespace = skipMany $ skipSatisfy (\c -> c == ' ' || c == '\t' || c == '\n')
  
sexp :: Parser SExpError (Datum Span)
sexp = do
  whitespace
  flip withSpan (\f s -> pure (f s)) $
    (DSimple <$> simple) <|>
    (DCompound <$> compound)
\end{code}
}
