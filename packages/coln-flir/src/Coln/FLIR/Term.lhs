\ignore{
\begin{code}
module Coln.FLIR.Term where

import Data.ByteString (ByteString)
import Data.Text (Text)

import SExp.Datum
\end{code}
}

\emph{Terms} in FLIR are quite simple, similar to terms in A-normal form or SSA. A \defcase{term} is either a \emph{variable} or a \emph{literal}; there are no compound expressions.\footnote{We may add simple arithmetic in the future.}

\defcase{Variables} are stored as \emph{forward indices}, which count from the beginning of the context, but are serialized as their name, for readability. This means that terms must be serialized in an environment which gives the name of each index.

\defcase{Literals} are used for strings, integers, and row IDs. Note that row ID literals may only appear in adhoc queries; they may not appear in a schema, as row IDs are only valid with respect to a pre-existing database, and a schema must make sense before such a database exist.

\begin{code}
data Term = Var Id | Literal Lit

data Lit
  =  LitString Text
  |  LitInt Int
  |  LitId ByteString Int

instance SerializeInEnv Term where
  serIn e = \case
    Var i      ->  serIn e i
    Literal l  ->  ser l
    
instance Serialize Lit where
  ser = \case
    LitString t           ->  ser $ DString t
    LitInt i              ->  ser i
    LitId hash counter  ->  ser (hash, counter)
\end{code}

