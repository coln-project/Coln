\ignore{
\begin{code}
module Coln.FLIR.ValType where

import Data.Text

import SExp.Tree
\end{code}
}

We support two primitive types in FLIR currently: |PrimString| and |PrimInt|. |PrimString| should be valid \textsc{Utf-8}, and |PrimInt| is 32-bit signed integers.

\begin{code}
data PrimType = PrimString | PrimInt

instance Serialize PrimType where
  ser = \case
    PrimString  ->  kw "string"
    PrimInt     ->  kw "int"
\end{code}

\noindent Values that may appear in a schema are then either of primitive type or row ID type. The parameter for the row ID is the name of a table, which must be a ground, cons, or union table.

\begin{code}
data ValType
  =  Prim PrimType
  |  RowID Symbol

instance Serialize ValType where
  ser = \case
    Prim pt  ->  ser pt
    RowID s  ->  ser s
\end{code}

\noindent We also define here types for \emph{bindings}, which are essentially just lists of variable names along with value types.

\begin{code}
data Binding = Binding { name :: Text, ty :: ValType }

instance Serialize Binding where
  ser b = ser (AVar b.name, b.ty)

type Bindings = [Binding]
\end{code}
