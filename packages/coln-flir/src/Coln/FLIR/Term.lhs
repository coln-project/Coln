\ignore{
\begin{code}
module Coln.FLIR.Term where

import Data.ByteString (ByteString)
import Data.Text (Text)

import SExp.Tree
\end{code}
}

Terms in FLIR are quite simple, similar to terms in A-normal form or SSA. A term is either a variable or a literal; there are no compound expressions.\footnote{We may add simple arithmetic in the future.}

\begin{code}
data Lit
  =  LitString Text
  |  LitInt Int
  |  LitHash ByteString Int

instance Serialize Lit where
  ser = \case
    LitString t           ->  ser $ AString t
    LitInt i              ->  ser i
    LitHash hash counter  ->  ser (hash, counter)

data Term = Var Id | Literal Lit

instance SerializeInEnv Term where
  serIn e = \case
    Var i      ->  serIn e i
    Literal l  ->  ser l
\end{code}

\noindent Note that hash literals may only appear in adhoc queries; they may not appear in a schema.
