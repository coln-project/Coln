\ignore{
\begin{code}
module Coln.FLIR.Prop where

import Coln.FLIR.Term
import Coln.FLIR.ValType

import SExp.Datum
import SExp.Deserialize
\end{code}
}

Before we can talk about rules (\S\ref{sec:rules}) and laws (\S\ref{sec:laws}), we must give their basic building blocks: propositions. A \defcase{conjunction} represents the conjunction of a list of \defcase{propositions}, each of which is either \begin{itemize}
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
  deriving (Eq, Show)

data Equation = Equation
  {  atType  :: ValType
  ,  lhs     :: Term
  ,  rhs     :: Term
  }
  deriving (Eq, Show)

data Prop = Atomic Atom | Equality Equation
  deriving (Eq, Show)

data Conjunction = Conjunction { props :: [Prop] }
  deriving (Eq, Show)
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

instance SerializeInEnv Prop where
  serIn e = \case
    Atomic a -> serIn e a
    Equality eq -> serIn e eq

instance SerializeInEnv Conjunction where
  serIn e p = compound_ $ kw "and" : fmap (serIn e) p.props
\end{code}

\ignore{
\begin{code}
instance DeserializeInEnv Atom where
  deserIn e d = do
    xs <- compound d
    case xs of
      [] -> unexpected "an atom (a list starting with a table symbol)" d
      t : rest -> do
        table <- deser t
        (rowId, args) <- case rest of
          r@(DCompound (DSimple (DKeyword "id") _ : _) _) : args -> do
            (_, i) <- tuple2 r
            i' <- deserIn e i
            pure (Just i', args)
          args -> pure (Nothing, args)
        Atom table rowId <$> collect (deserIn e <$> args)

instance DeserializeInEnv Equation where
  deserIn e d = headed "=" d \case
    [t, l, r] -> Equation <$> deser t <*> deserIn e l <*> deserIn e r
    args -> wrongLength (Just (loc d)) "arguments to `=`" 3 args

instance DeserializeInEnv Prop where
  deserIn e d = case d of
    DCompound (DSimple (DKeyword "=") _ : _) _ -> Equality <$> deserIn e d
    DCompound (DSimple (DSymbol _) _ : _) _ -> Atomic <$> deserIn e d
    _ -> unexpected "a clause (an atom or an equation)" d

instance DeserializeInEnv Conjunction where
  deserIn e d = headed "and" d \args -> Conjunction <$> collect (deserIn e <$> args)
\end{code}
}
