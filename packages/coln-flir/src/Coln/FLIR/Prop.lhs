\ignore{
\begin{code}
module Coln.FLIR.Prop where

import Coln.FLIR.Term
import Coln.FLIR.ValType

import SExp.Datum
\end{code}
}

Before we can talk about rules (\S\ref{sec:rules}) and laws (\S\ref{sec:laws}), we must give their basic building blocks: propositions. A \defcase{proposition} is a conjunction of \defcase{clauses}, each of which is either \begin{itemize}
  \item \defcase{atomic}, which is asserts an \emph{atom}, 
  \item \defcase{equality}, which asserts an \emph{equation}.
\end{itemize}
An \defcase{atom} is an application of a table name (viewed as a relation symbol) to arguments, with a special argument position for the row id. Atoms assert existence of a row in the table with the specified columns and row id. Fewer than the full number of columns may be given, in which case the specified arguments are the first \(k\) columns. An \defcase{equation} asserts the equality of the value of the left hand side and right hand side, which must be of the same type.

\begin{code}
data Atom = Atom
  {  table  :: Symbol
  ,  rowId  :: Maybe Term
  ,  args   :: [Term]
  }

data Equation = Equation
  {  atType  :: ValType
  ,  lhs     :: Term
  ,  rhs     :: Term
  }

data Clause = Atomic Atom | Equality Equation

data Prop = Prop { clauses :: [Clause] }
\end{code}

\noindent Because propositions contain terms, they must be serialized in an environment.

\begin{code}
instance SerializeInEnv Atom where
  serIn e a = compound_ (
    [ser a.table] ++
      (maybe [] (\t -> [compound_ [kw "id", serIn e t]]) a.rowId) ++
      (serIn e <$> a.args))

instance SerializeInEnv Equation where
  serIn e eq = compound_ [kw "=", ser eq.atType, serIn e eq.lhs, serIn e eq.rhs]

instance SerializeInEnv Clause where
  serIn e = \case
    Atomic a -> serIn e a
    Equality eq -> serIn e eq

instance SerializeInEnv Prop where
  serIn e p = compound_ $ kw "and" : fmap (serIn e) p.clauses
\end{code}
