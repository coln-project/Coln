\ignore{
\begin{code}
module Coln.FLIR.Query where

import Coln.FLIR.ValType
import Coln.FLIR.Prop

import SExp.Datum
import SExp.Deserialize
\end{code}
}

A \defcase{query} is essentially just half of a law or rule. It consists of a collection of bindings and then a proposition.

\begin{code}
data Query = Query
  { context :: Bindings
  , predicate :: Conjunction
  }
  deriving (Eq, Show)
\end{code}

Queries do not take place in schemas; they are submitted ad-hoc to the database engine. Therefore, row ID literals may exist within a query.

\begin{code}
instance Serialize Query where
  ser q = do
    let e = bindingsToEnv q.context
    compound_ [kw "query", ser q.context, serIn e q.predicate]
\end{code}

\ignore{
\begin{code}
instance Deserialize Query where
  deser d = headed "query" d \args -> case args of
    [c, p] -> do
      ctx <- deser c
      let e = bindingsToEnv ctx
      pred <- deserIn e p
      pure $ Query ctx pred
    args -> wrongLength (Just (loc d)) "query body" 2 args
\end{code}
}
