\ignore{
\begin{code}
module Coln.FLIR.Table where

import Coln.FLIR.ValType
import SExp.Tree
\end{code}
}

There are four table variants in FLIR.

\begin{code}
newtype PrimaryKey = PrimaryKey { columns :: Int }

instance Serialize PrimaryKey where
  ser (PrimaryKey k) = ser (kw "primarykey", k)

data TableVariant
  =  Ground (Maybe PrimaryKey)
  |  View
  |  Cons
  |  Union [Symbol]

instance Serialize TableVariant where
  ser = \case
    Ground (Just pk) -> ser (kw "ground", pk)
    Ground Nothing -> ser [kw "ground"]
    View -> kw "view"
    Cons -> kw "cons"
    Union summands -> ser ([kw "union"] ++ fmap ser summands)
\end{code}

\noindent A table then consists of a choice of table variant and a list of columns. Note that the list of columns is a |Bindings|. This may seem a little odd but corresponds to seeing a table as a predicate; one can see the columns of the table as the arguments to the predicate. 

\begin{code}
data Table = Table
  {  variant :: TableVariant
  ,  columns :: Bindings
  }
\end{code}

\begin{code}
instance Serialize Table where
  ser t = ser (kw "table", t.variant, t.columns)
\end{code}
