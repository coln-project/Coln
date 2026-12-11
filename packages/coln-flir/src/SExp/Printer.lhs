\ignore{
\begin{code}
module SExp.Printer where

import Data.Char (ord, chr, isLetter, isDigit)
import Data.Text (Text)
import qualified Data.Text as T
import Prettyprinter
import Data.ByteString.Base64 (encodeBase64)
import Data.Base64.Types (extractBase64)

import SExp.Tree
\end{code}
}

We now define how to print s-expressions. We use a pretty-printing library so that @(1 2 3)@ can be laid out on a single line, but longer s-expressions get broken up onto multiple lines. The important things to know about the pretty printing library are the following.

\begin{enumerate}
  \item There is a typeclass |Pretty a| which provides a function |pretty| that converts most things into |Doc ann| (do not worry about the meaning of |ann|, it is not relevant here).
  \item Two instances of |Doc ann| may be concatenated with |<>|.
\end{enumerate}

\noindent With this in mind, the core of the pretty printing is as follows.

\begin{code}
instance Pretty Atom where
  pretty = \case
    AInt i              ->  pretty i
    AString t           ->  "\"" <> escapeForDelim '"' t <> "\""
    AVar v              ->  "%" <> wordSafe v
    ASymbol (Symbol t)  ->   "'" <> wordSafe t
    AKeyword t          ->  wordSafe t
    AHash h             ->  "#" <> pretty (extractBase64 $ encodeBase64 h)

instance Pretty (SExp a) where
  pretty = \case
    Atom a _       ->  pretty a
    Group exprs _  ->  "(" <> group (nest 1 (vsep (map pretty exprs))) <> ")"
\end{code}

\noindent We also have a convention for formatting atoms in \LaTeX.

\begin{itemize}
  \item Integers are just integers, so |Int 4| becomes \(4\).
  \item Strings are teletype font, so |String "hello"| becomes \(\str{hello}\).
  \item Variables are italic, so |Var "x"| becomes \(\var{x}\).
  \item Names are sans-serif, so |Name "vertex"| becomes \(\name{vertex}\).
  \item Keywords are bold, so |Keyword "ground"| becomes \(\kw{ground}\).
  \item Hashes are also teletype, so |Hash "3ab3"| becomes \(\hash{3ab3}\).
\end{itemize}

\noindent For instance, we would format
%
\begin{verbatim}
(def 'foo (table (ground (primarykey 1)) ((%a 'vertex) (%b i32))))
\end{verbatim}%
%
\noindent as
%
\[(\kw{def}\,\name{foo}\,(\kw{table}\,(\kw{ground}\,(\kw{primarykey}\,1))\,((a\,\name{vertex})\,(b\,\kw{i32}))))\]
  
The fiddly part is in the |escapeForDelim| and |wordSafe| functions. All elements of the type |SExp ()| are valid s-expressions, which poses a problem because atoms contain arbitrary |Text|, which might include, for instance, spaces, quotes, parentheses, etc. We would like to safely handle these edge cases while not overly burdening the common case. For strings, we use the same encoding as JSON. for ``words'' (|Var|, |Name|, |Keyword|), we do this by using backticks to surround the text content of atoms with ``non-word'' characters, and escape the content of those backticks with the same algorithm as strings, except treating backtick specially instead of quote.

\begin{code}
needsEscape :: Char -> Char -> Bool
needsEscape delim c = c == delim || c == '\\' || c < '\x20'

escape :: Char -> Char -> Doc ann
escape delim = \case
  c | c == delim  ->  "\\" <> pretty delim
  '\\'            ->  "\\\\"
  '\n'            ->  "\\n"
  '\r'            ->  "\\r"
  '\t'            ->  "\\t"
  '\b'            ->  "\\b"
  '\f'            ->  "\\f"
  c               ->  "\\u00" <> hex (ord c `quot` 16) <> hex (ord c `rem` 16)

hex :: Int -> Doc ann
hex n
  | n < 10 = pretty $ chr (n + ord '0')
  | otherwise = pretty $ chr ((n - 10) + ord 'a')

escapeForDelim :: Char -> Text -> Doc ann
escapeForDelim d t = do
  let (prefix, rest) = T.break (needsEscape d) t
  pretty prefix <>
    case T.uncons rest of
      Nothing      -> mempty
      Just (c, cs) -> escape d c <> escapeForDelim d cs

validWordStart :: Char -> Bool
validWordStart c = isLetter c || c == '.' || c == '/'

validWordInner :: Char -> Bool
validWordInner c = validWordStart c || isDigit c

wordSafe :: Text -> Doc ann
wordSafe t = case T.uncons t of
  Nothing      -> "``"
  Just (c, cs) -> do
    let needsEscape = not (validWordStart c && T.all validWordInner cs)
    if needsEscape
      then "`" <> escapeForDelim '`' t <> "`"
      else pretty t
\end{code}



