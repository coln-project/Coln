\ignore{
\begin{code}
module Coln.FLIR.Term where

import Data.ByteString (ByteString)
import Data.Text (Text)

import SExp.Datum
import SExp.Deserialize
import Prettyprinter
\end{code}
}

\emph{Terms} in FLIR are quite simple, similar to terms in A-normal form or SSA. A \defcase{term} is either a \emph{variable} or a \emph{literal}; there are no compound expressions.\footnote{We may add simple arithmetic in the future.}

\defcase{Variables} are stored as \emph{forward indices}, which count from the beginning of the context, but are serialized as their name, for readability. This means that terms must be serialized in an environment which gives the name of each index.

\defcase{Primitive literals} are used for strings and integers. Note that row ID literals may only appear in adhoc queries; they may not appear in a schema, as row IDs are only valid with respect to a pre-existing database, and a schema must make sense before such a database exist.

\begin{code}
data Term = Var Id | LitPrim PrimLiteral | LitId ByteString Int
  deriving (Eq, Show)

data PrimLiteral
  =  LitString Text
  |  LitInt Int
  deriving (Eq, Show)

instance Pretty PrimLiteral where
  pretty = \case
    LitInt i -> pretty i
    LitString t -> "\"" <> pretty t <> "\""

instance SerializeInEnv Term where
  serIn e = \case
    Var i      ->  serIn e i
    LitPrim l  ->  ser l
    LitId h c  ->  ser (h, c)
    
instance Serialize PrimLiteral where
  ser = \case
    LitString t           ->  ser $ DString t
    LitInt i              ->  ser i
\end{code}

\ignore{
\begin{code}
instance Deserialize PrimLiteral where
  deser = \case
    DSimple (DString t) _ -> pure (LitString t)
    DSimple (DInt i) _ -> pure (LitInt i)
    d -> unexpected "a string or integer literal" d

instance DeserializeInEnv Term where
  deserIn e d = case d of
    DSimple (DVar _) _ -> Var <$> deserIn e d
    DSimple (DString _) _ -> LitPrim <$> deser d
    DSimple (DInt _) _ -> LitPrim <$> deser d
    DCompound _ _ -> uncurry LitId <$> deser d
    _ -> unexpected "a term (a variable, literal, or row ID literal)" d
\end{code}
}
