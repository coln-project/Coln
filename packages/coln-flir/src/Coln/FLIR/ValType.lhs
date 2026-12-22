\ignore{
\begin{code}
module Coln.FLIR.ValType where

import Data.Text
import Data.Vector qualified as V

import SExp.Datum
import SExp.Deserialize
\end{code}
}

A \defcase{type} in FLIR is either \emph{primitive} or a \emph{row ID}. \defcase{Primitive types} currently consist of just |PrimString| and |PrimInt|. |PrimString| should be valid \textsc{Utf-8}, and |PrimInt| is 32-bit signed integers.
The parameter for a \defcase{row ID type} is the name of a table, which must be a ground, cons, or union table (that is, not a view table; view tables do not have user-facing stable row ids).

\begin{code}
data ValType
  =  Prim PrimType
  |  RowID Symbol
  deriving (Eq, Show)

data PrimType = PrimString | PrimInt
  deriving (Eq, Show)
\end{code}


\begin{code}
instance Serialize PrimType where
  ser = \case
    PrimString  ->  kw "string"
    PrimInt     ->  kw "int"

instance Serialize ValType where
  ser = \case
    Prim pt  ->  ser pt
    RowID s  ->  ser s
\end{code}

\noindent We also define here types for \emph{bindings}, which are essentially just lists of variable names along with value types.

\begin{code}
type LocalName = Text

data Binding = Binding { name :: Text, ty :: ValType }
  deriving (Eq, Show)

instance Serialize Binding where
  ser b = ser (DVar b.name, b.ty)

type Bindings = [Binding]
  
bindingsToEnv :: Bindings -> Env
bindingsToEnv = Env . V.fromList . fmap (.name)
\end{code}

\ignore{
\begin{code}
instance Deserialize PrimType where
  deser d = keywordCases d [("string", pure PrimString), ("int", pure PrimInt)]

instance Deserialize ValType where
  deser d = case d of
    DSimple (DSymbol s) _ -> pure (RowID s)
    DSimple (DKeyword _) _ -> Prim <$> deser d
    _ -> unexpected "a type (a primitive type keyword or a table symbol)" d

instance Deserialize Binding where
  deser d = do
    (x, t) <- tuple2 d
    Binding <$> var x <*> deser t
\end{code}
}
