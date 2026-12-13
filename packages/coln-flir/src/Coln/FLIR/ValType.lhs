\ignore{
\begin{code}
module Coln.FLIR.ValType where

import Data.Text
import Data.Vector qualified as V

import SExp.Datum
\end{code}
}

A \defcase{type} in FLIR is either \emph{primitive} or a \emph{row ID}. \defcase{Primitive types} currently consist of just |PrimString| and |PrimInt|. |PrimString| should be valid \textsc{Utf-8}, and |PrimInt| is 32-bit signed integers.
The parameter for a \defcase{row ID type} is the name of a table, which must be a ground, cons, or union table (that is, not a view table; view tables do not have user-facing stable row ids).

\begin{code}
data ValType
  =  Prim PrimType
  |  RowID Symbol

data PrimType = PrimString | PrimInt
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

instance Serialize Binding where
  ser b = ser (DVar b.name, b.ty)

type Bindings = [Binding]
  
bindingsToEnv :: Bindings -> Env
bindingsToEnv = Env . V.fromList . fmap (.name)
\end{code}
