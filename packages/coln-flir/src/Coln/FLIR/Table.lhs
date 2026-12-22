\ignore{
\begin{code}
module Coln.FLIR.Table where

import Coln.FLIR.ValType
import SExp.Datum
import SExp.Deserialize
\end{code}
}

Tables in FLIR are similar to tables in a typical database; they have rows and columns. However, there are four different kinds of table in FLIR (called \emph{table variants}), and they are all used for distinct purposes.

\begin{code}
newtype PrimaryKey = PrimaryKey { columns :: Int }
  deriving (Eq, Show)

instance Serialize PrimaryKey where
  ser (PrimaryKey k) = ser (kw "primarykey", k)

data TableVariant
  =  Ground (Maybe PrimaryKey)
  |  View
  |  Cons
  |  Union [Symbol]
  deriving (Eq, Show)

instance Serialize TableVariant where
  ser = \case
    Ground (Just pk) -> ser (kw "ground", pk)
    Ground Nothing -> ser [kw "ground"]
    View -> kw "view"
    Cons -> kw "cons"
    Union summands -> ser ([kw "union"] ++ fmap ser summands)
\end{code}

\noindent To declare a table, we simply give its variant and a list of columns. Note that the list of columns is a |Bindings|. This may seem a little odd but corresponds to seeing a table as a predicate; one can see the columns of the table as the arguments to the predicate. 

\begin{code}
data TableSpec = TableSpec
  {  variant  :: TableVariant
  ,  columns  :: Bindings
  }
  deriving (Eq, Show)
\end{code}

\begin{code}
instance SerializeMany TableSpec where
  serMany t = [ser t.variant, ser t.columns]
\end{code}

\noindent We discuss the meaning of the different table variants in \S\ref{sec:semantics}.

\ignore{
\begin{code}
instance Deserialize PrimaryKey where
  deser d = headed "primarykey" d \case
    [k] -> PrimaryKey <$> deser k
    args -> wrongLength (Just (loc d)) "argument to `primarykey`" 1 args

instance Deserialize TableVariant where
  deser d = case d of
    DSimple _ _ -> keywordCases d [("view", pure View), ("cons", pure Cons)]
    DCompound _ _ ->
      headedCases
        d
        [ ( "ground"
          , \case
              [] -> pure (Ground Nothing)
              [pk] -> Ground . Just <$> deser pk
              args -> wrongLength (Just (loc d)) "or fewer arguments to `ground`" 1 args
          )
        , ("union", \args -> Union <$> collect (deser <$> args))
        ]

instance DeserializeMany TableSpec where
  deserMany = \case
    [v, cs] -> TableSpec <$> deser v <*> deser cs
    xs -> wrongLength Nothing "elements in a table declaration" 2 xs
\end{code}
}
